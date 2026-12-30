#!/usr/bin/env python3
"""What the retention assistant of a new build would newly delete, and what it would move to In-Place Archives. Read only.

Usage (as a user that can read the store, best the service user):
    sudo -u exmail python3 -I retention-impact.py /opt/exmail/data/store.db [--days 0,1,30,365]

It opens the database with mode=ro, reads one snapshot, and prints counts per account id: no subjects, no addresses.
It replays one assistant pass (crates/ex-directory/src/mrm.rs, run_mailbox) under both rules.

Archives: the builds before this change never processed them, so everything the pass would delete there is new. That is
what is in the archive already and what the primary mailbox's pass at that time moves there, with the folder tags the
archive takes from the primary mailbox's folders of the same name. Also new: the archive's Recoverable Items now follow
the user's RetainDeletedItemsFor instead of the database's, which can destroy items there earlier.

Deletions, compared with 52a1bd39: a personal delete tag that the mailbox's policy does not link now stays on what
carries it, with its own period.

Moves to the archive, for mailboxes that have one: all the pass would move, and how many of them the build before this
change would not have moved (it moved by the default archive tag only, never from Sent Items, Drafts, Junk Email or
Deleted Items; now personal archive tags of items and folders count, and those folders are no longer left out).

"+0d" is what the next pass would delete beyond the old rule (or move); "+30d" / "+365d" the same for a pass run that much later
(without new mail or changes in between).
"""
import argparse
import json
import os
import pathlib
import sqlite3
import struct
import sys
import urllib.parse
import uuid
from datetime import datetime, timedelta, timezone

ALL_CONTENT = "*"
VOICE_MAIL = "IPM.Note.Microsoft.Voicemail*"
DELETES = ("DeleteAndAllowRecovery", "PermanentlyDelete")
EXPLICIT_TAG = 1
AUTOTAG = 4
FAI = 64
I32_MAX = 2**31 - 1

# (property id, type) of the retention properties.
POLICY_TAG = 0x30190102
RETENTION_PERIOD = 0x301A0003
START_DATE_ETC = 0x301B0102
RETENTION_DATE = 0x301C0040
RETENTION_FLAGS = 0x301D0003
ARCHIVE_TAG = 0x30180102
ARCHIVE_PERIOD = 0x301E0003
ARCHIVE_DATE = 0x301F0040
# Folders (and what is below them) the earlier build never archived from.
PREVIOUSLY_SKIPPED = {"drafts", "calendar", "tasks", "contacts", "deleteditems", "junkemail", "outbox", "sentitems"}

ELC_TYPE = {
    "inbox": "Inbox", "drafts": "Drafts", "sentitems": "SentItems", "deleteditems": "DeletedItems",
    "junkemail": "JunkEmail", "outbox": "Outbox", "calendar": "Calendar", "contacts": "Contacts", "tasks": "Tasks",
    "notes": "Notes", "journal": "Journal", "conversationhistory": "ConversationHistory",
}


def same(a, b):
    """eq_ignore_ascii_case."""
    return a.encode().lower() == b.encode().lower()


def as_uuid(s):
    try:
        return uuid.UUID(s)
    except (ValueError, TypeError, AttributeError):
        return uuid.UUID(int=0)


# ---------------------------------------------------------------- tags

def deletes(t):
    return bool(t["retention_enabled"]) and t["age_secs"] is not None and t["action"] in DELETES


def is_archive(t):
    return t["action"] == "MoveToArchive"


def honoured(t, opted):
    if deletes(t) and any(o["never_delete"] and as_uuid(o["retention_id"]) == t["id"] for o in opted):
        return dict(t, age_secs=None)
    return t


def mailbox_tags(policy, all_tags, opted, new_rule):
    linked = []
    for name in policy["links"]:
        t = next((t for t in all_tags if same(t["name"], name)), None)
        if t:
            linked.append(t)
    tags = [honoured(t, opted) for t in linked]
    for o in opted:
        oid = as_uuid(o["retention_id"])
        found = next((t for t in all_tags if t["id"] == oid), None)
        listed = any(t["id"] == oid for t in tags)
        if found and found["kind"] == "Personal":
            if not listed:
                tags.append(honoured(found, opted))
        elif o["never_delete"]:
            tags = [t for t in tags if t["id"] != oid]
            tags.append({"id": oid, "name": o["name"], "kind": "Personal", "retention_enabled": True,
                         "action": "DeleteAndAllowRecovery", "age_secs": None, "message_class": ALL_CONTENT})
    have = {t["id"] for t in tags}
    adrift = [t for t in all_tags
              if t["kind"] == "Personal" and (new_rule or (not is_archive(t) and not deletes(t))) and t["id"] not in have]
    return tags + adrift


class Tags:
    def __init__(self, tags):
        self.tags = tags
        self.map = {}
        for t in tags:
            self.map.setdefault(t["id"], t)

    def by_id(self, g):
        return self.map.get(g)

    def setting(self, g):
        t = self.by_id(g)
        if not t or not t["retention_enabled"] or t["age_secs"] is None:
            return None
        return min(int(t["age_secs"] / 86400), I32_MAX), t["action"]

    def default_delete_tag(self, voicemail):
        def pick(cls):
            return next((t for t in self.tags if t["kind"] == "All" and t["retention_enabled"]
                         and t["action"] != "MoveToArchive" and same(t["message_class"], cls)), None)
        return (voicemail and pick(VOICE_MAIL)) or pick(ALL_CONTENT)

    def archive_days(self, g):
        s = self.setting(g)
        return s[0] if s and s[1] == "MoveToArchive" else 0

    def default_archive_age_days(self):
        ages = [min(int(t["age_secs"] / 86400), I32_MAX) for t in self.tags
                if t["kind"] == "All" and t["retention_enabled"] and t["action"] == "MoveToArchive"
                and t["age_secs"] is not None and t["message_class"] == ALL_CONTENT]
        return min(ages) if ages else None

    def folder_type_tag(self, kind):
        return next((t for t in self.tags if t["kind"] == kind and not is_archive(t)), None)


# ---------------------------------------------------------------- properties

def filetime_to_date(ft):
    if ft >= 2**63:
        ft -= 2**64
    try:
        return datetime(1601, 1, 1, tzinfo=timezone.utc) + timedelta(microseconds=ft // 10)
    except (OverflowError, ValueError):
        return None


def props_from(rows):
    """rows: {tag: value blob} in the NSPI wire form the store keeps."""
    p = {"tag": None, "period": None, "start": None, "date": None, "flags": None,
         "atag": None, "aperiod": None, "adate": None}
    for key, tag in (("tag", POLICY_TAG), ("atag", ARCHIVE_TAG)):
        b = rows.get(tag)
        if b is not None and len(b) >= 21 and b[0] != 0 and struct.unpack_from("<I", b, 1)[0] == 16:
            p[key] = uuid.UUID(bytes_le=bytes(b[5:21]))
    for key, tag in (("period", RETENTION_PERIOD), ("flags", RETENTION_FLAGS), ("aperiod", ARCHIVE_PERIOD)):
        b = rows.get(tag)
        if b is not None and len(b) >= 4:
            p[key] = struct.unpack_from("<i", b, 0)[0]
    b = rows.get(START_DATE_ETC)
    if b is not None and len(b) >= 17 and b[0] != 0 and struct.unpack_from("<I", b, 1)[0] == 12:
        ft = struct.unpack_from("<Q", b, 9)[0]
        p["start"] = (struct.unpack_from("<i", b, 5)[0], filetime_to_date(ft) if ft else None)
    for key, tag in (("date", RETENTION_DATE), ("adate", ARCHIVE_DATE)):
        b = rows.get(tag)
        if b is not None and len(b) >= 8:
            p[key] = filetime_to_date(struct.unpack_from("<Q", b, 0)[0])
    return p


def parse_time(s):
    if not isinstance(s, str):
        return None
    s = s.strip().replace(" ", "T", 1)
    if s.endswith(("Z", "z")):
        s = s[:-1] + "+00:00"
    # Python reads at most microseconds.
    if "." in s:
        head, rest = s.split(".", 1)
        digits = len(rest) - len(rest.lstrip("0123456789"))
        s = head + "." + rest[:digits][:6].ljust(6, "0") + rest[digits:]
    try:
        d = datetime.fromisoformat(s)
    except ValueError:
        return None
    return d if d.tzinfo else d.replace(tzinfo=timezone.utc)


# ---------------------------------------------------------------- the pass

def retainable(cls):
    c = cls.lower()
    return not (c.startswith(("ipm.contact", "ipm.distlist", "ipm.document", "ipm.file"))
                or c in ("ipm.rule.message", "ipm.rule.version2.message", "ipm.extendedrule.message"))


def conflictable(cls):
    return cls.lower().startswith(("ipm.appointment", "ipm.task", "ipm.schedule.meeting"))


def start_date(item, folder_role, existing, now):
    """existing: None, or (days, date or None). Returns (date or None, estimated)."""
    if folder_role == "deleteditems":
        return (existing[1] if existing is not None else now), False
    c = item["class"].lower()
    if c.startswith(("ipm.appointment", "ipm.task")):
        try:
            p = json.loads(item["props"]) or {}
        except ValueError:
            p = {}
        rec = p.get("recurrence") if isinstance(p, dict) else None
        if c.startswith("ipm.appointment"):
            p = p if isinstance(p, dict) else {}
            if not isinstance(rec, dict):
                return parse_time(p.get("end")) or parse_time(p.get("start")), False
            if (rec.get("range") or {}).get("type", "no_end") == "no_end":
                return None, False
            # The end of the last occurrence needs the series expanded: take the date an earlier pass stored.
            return (existing[1] if existing else None), True
        if isinstance(rec, dict):
            return None, False
    return item["received"], False


def slushy_equal(a, b):
    if a is None or b is None:
        return a is None and b is None
    return abs((a - b).total_seconds()) < 86400


def date_after(start, days):
    if start is None or days == 0:
        return None
    try:
        return start + timedelta(days=days)
    except OverflowError:
        return None


def synchronize_folder(cur, role, parent, pt):
    new = dict(cur)
    kind = ELC_TYPE.get(role)
    if kind:
        t = pt.folder_type_tag(kind)
        want = t["id"] if t else None
        if want != cur["tag"]:
            new["tag"] = want
            if want is not None:
                new["flags"] = (cur["flags"] or 0) | EXPLICIT_TAG
            elif cur["flags"] is not None:
                new["flags"] = cur["flags"] & ~EXPLICIT_TAG
    else:
        explicit = cur["flags"] is not None and cur["flags"] & EXPLICIT_TAG != 0
        known = cur["tag"] is not None and pt.by_id(cur["tag"]) is not None
        if not (explicit and known):
            inherited = parent["tag"] if parent else None
            t = pt.by_id(inherited) if inherited is not None else None
            if not (t and t["kind"] == "Personal"):
                inherited = None
            if inherited != cur["tag"]:
                new["tag"] = inherited
                if cur["flags"] is not None:
                    new["flags"] = cur["flags"] & ~EXPLICIT_TAG
    if new["atag"] is not None and pt.by_id(new["atag"]) is None:
        new["atag"] = None
    return new


def synchronize_item(item, cur, folder, folder_archive, folder_role, pt, now):
    cls = item["class"].lower()
    new = dict(cur)
    g0 = cur["tag"]

    def known(g):
        return g is not None and pt.by_id(g) is not None

    autotag = cur["flags"] is not None and cur["flags"] & AUTOTAG != 0
    implicit = cur["period"] is None or autotag
    effective = folder["tag"]
    if effective is None:
        t = pt.default_delete_tag(cls.startswith("ipm.note.microsoft.voicemail"))
        effective = t["id"] if t else None
    val = g0
    tag_changed = False
    estimated = False
    if implicit or (cur["period"] is not None and not known(g0)):
        if effective != g0:
            eff = pt.by_id(effective) if effective is not None else None
            skip = bool(eff and eff["kind"] == "All" and pt.setting(eff["id"]) is None) \
                or ((eff is None or eff["kind"] != "Personal") and autotag and known(g0))
            if not skip:
                tag_changed = True
                val = effective
                new["tag"] = effective
                new["period"] = None
        elif autotag:
            new["period"] = None
    # The archive tag: one set on the item (it has a period) stays, else the folder's.
    atag_known = cur["atag"] is not None and pt.by_id(cur["atag"]) is not None
    if not (atag_known and cur["aperiod"] is not None):
        if folder_archive is not None and (cur["atag"] is None or cur["aperiod"] is None or not atag_known):
            new["atag"] = folder_archive
        elif cur["atag"] is not None:
            new["atag"] = None
    archive_changed = new["atag"] != cur["atag"]
    start = None
    if val is not None or new["atag"] is not None:
        existing = cur["start"]
        sd = existing
        start_needed = existing is None
        recompute = conflictable(cls) and folder_role != "deleteditems"
        if start_needed or recompute:
            s, estimated = start_date(item, folder_role, existing, now)
            if start_needed or existing[1] != s:
                sd = (existing[0] if existing else 0, s)
        t = pt.default_delete_tag(cls.startswith("ipm.note.microsoft.voicemail"))
        setting = pt.setting(t["id"]) if t else None
        default_days = setting[0] if setting else 0
        if sd is not None:
            sd = (default_days, sd[1])
        new["start"] = sd
        start = sd[1] if sd else None
    if val is not None:
        default_days = new["start"][0] if new["start"] else 0
        tag = pt.by_id(val)
        if tag and tag["kind"] != "All":
            setting = pt.setting(val)
            period = setting[0] if setting else 0
        else:
            period = default_days
        date = date_after(start, period)
        if cur["period"] is not None and new["period"] is not None and cur["period"] != period:
            new["period"] = period
        if not slushy_equal(date, cur["date"]):
            new["date"] = date
    elif tag_changed:
        new["date"] = None
        new["period"] = None
    if new["atag"] is not None:
        days = pt.archive_days(new["atag"])
        date = date_after(start, days)
        if cur["aperiod"] is not None:
            new["aperiod"] = days
        if not slushy_equal(date, cur["adate"]):
            new["adate"] = date
    elif archive_changed:
        new["adate"] = None
        new["aperiod"] = None
    return new, estimated


def run_pass(mailbox, policy, all_tags, opted, new_rule, now, held=False, state=None):
    """The items the pass would delete {item id: (action, tag, folder)}, move to the archive under the new rules and under
    the previous ones (sets of ids), and whether a date had to be estimated. held: a retention hold, nothing expires or moves. state: a dict that gets the
    folders' and items' properties after the pass."""
    pt = Tags(mailbox_tags(policy, all_tags, opted, new_rule))
    day_start = now.replace(hour=0, minute=0, second=0, microsecond=0)
    by_id = {f["id"]: f for f in mailbox["folders"]}

    def chain(f):
        for _ in range(256):
            if f is None:
                return
            yield f
            f = by_id.get(f["parent"])

    folder_props = {}
    for f in sorted(mailbox["folders"], key=lambda f: (sum(1 for _ in chain(f)), f["id"])):
        folder_props[f["id"]] = synchronize_folder(f["props"], f["role"], folder_props.get(f["parent"]), pt)
    gone, estimated = {}, set()
    moved, moved_before = set(), set()
    stamped = {}
    if state is not None:
        state.update(folders=folder_props, items=stamped)
    default_days = pt.default_archive_age_days() if mailbox["archive"] else None
    for f in mailbox["folders"]:
        farchive = next((folder_props[x["id"]]["atag"] for x in chain(f) if folder_props[x["id"]]["atag"] is not None), None)
        skipped_before = any(x["role"] in PREVIOUSLY_SKIPPED for x in chain(f))
        for item in mailbox["items"].get(f["id"], ()):
            new, guess = synchronize_item(item, item["ret"], folder_props[f["id"]], farchive, f["role"], pt, now)
            stamped[item["id"]] = new
            if guess:
                estimated.add(item["id"])
            if held:
                continue
            expired = new["tag"] is not None and new["date"] is not None and new["date"] <= day_start
            if mailbox["archive"] and not expired and item["size"] < I32_MAX:
                old_enough = default_days is not None and item["received"] is not None \
                    and now - item["received"] > timedelta(days=default_days)
                calendar = conflictable(item["class"])
                if new["atag"] is not None:
                    due = new["adate"] is not None and new["adate"] <= day_start and pt.archive_days(new["atag"]) > 0
                else:
                    due = old_enough
                if due and (not calendar or f["role"] == "deleteditems"):
                    moved.add(item["id"])
                if old_enough and not calendar and not skipped_before:
                    moved_before.add(item["id"])
            if not expired:
                continue
            setting = pt.setting(new["tag"])
            if setting and setting[1] in DELETES:
                gone[item["id"]] = (setting[1], new["tag"], f["id"])
    return gone, moved, moved_before, estimated


# ---------------------------------------------------------------- the archive

def loose_key(name):
    return "".join(c for c in name.lower() if c.isalnum())


def child(folders, parent, name):
    return next((t for t in folders if t["parent"] == parent and (t["name"] == name or loose_key(t["name"]) == loose_key(name))),
                None)


def archive_tags_of(source, props, target):
    """FolderTuple.AssignTagPropsToFolder."""
    new = dict(target)
    for k in ("tag", "period", "flags", "atag", "aperiod"):
        new[k] = props[k]
    if props["tag"] is not None and ELC_TYPE.get(source["role"]):
        new["flags"] = (new["flags"] or 0) | EXPLICIT_TAG
    return new


def archive_after(primary, archive, state, moved):
    """The archive as its pass finds it: folder tags taken from the primary mailbox, the moved items added."""
    by_id = {f["id"]: f for f in primary["folders"]}
    folders = [dict(f) for f in archive["folders"]]
    items = {f: list(v) for f, v in archive["items"].items()}

    def depth(f):
        n = 0
        while f is not None and n < 256:
            f, n = by_id.get(f["parent"]), n + 1
        return n

    matched = {primary["root"]: archive["root"]}
    for f in sorted(primary["folders"], key=lambda f: (depth(f), f["id"])):
        parent = matched.get(f["parent"])
        t = child(folders, parent, f["name"]) if parent is not None else None
        if t:
            matched[f["id"]] = t["id"]
            t["props"] = archive_tags_of(f, state["folders"][f["id"]], t["props"])
    empty = props_from({})
    next_id = -1
    for source, list_ in primary["items"].items():
        going = [i for i in list_ if i["id"] in moved]
        if not going:
            continue
        path, f = [], by_id.get(source)
        while f is not None and len(path) <= 64:
            path.append(f)
            f = by_id.get(f["parent"])
        parent = archive["root"]
        for f in reversed(path):
            t = child(folders, parent, f["name"])
            if not t:
                t = {"id": next_id, "parent": parent, "role": None, "name": f["name"],
                     "props": archive_tags_of(f, state["folders"][f["id"]], empty)}
                next_id -= 1
                folders.append(t)
            parent = t["id"]
        items.setdefault(parent, []).extend(dict(i, ret=state["items"][i["id"]]) for i in going)
    return {"folders": folders, "items": items, "archive": False, "root": archive["root"]}


def attrs_of(db, account):
    return dict(db.execute("SELECT name, value FROM account_attr WHERE account_id = ?", (account,)))


def on_retention_hold(attrs, now):
    start, end = parse_time(attrs.get("retention.hold_start")), parse_time(attrs.get("retention.hold_end"))
    return attrs.get("retention.hold") == "true" and (start is None or now >= start) and (end is None or now <= end)


def purged_earlier(db, attrs, archive_attrs, archive_id, now):
    """Items of the archive's Recoverable Items that the owner's window destroys at `now` and the old one would keep."""
    if attrs.get("retention.litigation_hold") == "true":
        return 0
    default = dir_meta(db, "db.deleted_item_retention_seconds")
    default = int(default) if default is not None else 14 * 86400

    def window(a):
        if a.get("retention.use_database_defaults", "true") == "true":
            return default
        try:
            return int(a.get("retention.deleted_items_seconds"))
        except (TypeError, ValueError):
            return default

    new, old = window(attrs), window(archive_attrs)
    at = int(now.timestamp())
    return db.execute("SELECT count(*) FROM item_dumpster WHERE account_id = ? AND deleted_at <= ? AND deleted_at > ?",
                      (archive_id, at - new, at - old)).fetchone()[0]


# ---------------------------------------------------------------- the store

def dir_meta(db, key):
    row = db.execute("SELECT value FROM dir_meta WHERE key = ?", (key,)).fetchone()
    return json.loads(row[0]) if row else None


def load_mailbox(db, account):
    folders = []
    for fid, parent, role, hidden, name in db.execute(
            "SELECT id, parent_id, role, hidden, display_name FROM folder WHERE account_id = ? AND deleted = 0 AND special IS NULL "
            "ORDER BY id", (account,)):
        if hidden or role in ("root", "msgfolderroot", "outbox"):
            continue
        rows = dict(db.execute("SELECT tag, value FROM folder_prop WHERE folder_id = ?", (fid,)))
        folders.append({"id": fid, "parent": parent, "role": role, "name": name, "props": props_from(rows)})
    root = db.execute("SELECT id FROM folder WHERE account_id = ? AND role = 'msgfolderroot'", (account,)).fetchone()
    overlay = {}
    for item_id, tag, value in db.execute(
            "SELECT p.item_id, p.tag, p.value FROM item_prop p JOIN item i ON i.id = p.item_id "
            "WHERE i.account_id = ? AND p.tag BETWEEN ? AND ?", (account, ARCHIVE_TAG, 0x301FFFFF)):
        overlay.setdefault(item_id, {})[tag] = value
    wanted = {f["id"] for f in folders}
    items = {}
    for item_id, fid, cls, received, props, size in db.execute(
            "SELECT id, folder_id, item_class, received_at, props, size FROM item WHERE account_id = ? AND (flags & ?) = 0",
            (account, FAI)):
        if fid not in wanted or not retainable(cls):
            continue
        ret = props_from(overlay.get(item_id, {}))
        items.setdefault(fid, []).append({"id": item_id, "class": cls, "received": parse_time(received),
                                          "props": props, "ret": ret, "size": size or 0})
    try:
        row = db.execute("SELECT archive_id FROM archive_link WHERE primary_id = ? AND active = 1", (account,)).fetchone()
    except sqlite3.OperationalError:
        row = None
    return {"folders": folders, "items": items, "archive": row[0] if row else False, "root": root[0] if root else None}


def analyse(db, offsets, now):
    """[(account id, {offset: (newly, kept_now)}, notes)] for every mailbox with a retention policy."""
    tags = dir_meta(db, "retention_tags")
    policies = dir_meta(db, "retention_policies")
    accounts = [r[0] for r in db.execute("SELECT id FROM account WHERE kind NOT IN ('public', 'archive') ORDER BY id")]
    out = []
    for account in accounts:
        row = db.execute("SELECT value FROM account_attr WHERE account_id = ? AND name = 'retention.policy'",
                         (account,)).fetchone()
        if not row:
            # No policy, but the window of the archive's Recoverable Items changes all the same.
            try:
                link = db.execute("SELECT archive_id FROM archive_link WHERE primary_id = ? AND active = 1", (account,)).fetchone()
            except sqlite3.OperationalError:
                link = None
            if link:
                counts = [(d, purged_earlier(db, attrs_of(db, account), attrs_of(db, link[0]), link[0], now + timedelta(days=d)))
                          for d in offsets]
                if any(n for _, n in counts):
                    out.append((account, None, "no retention policy; destroyed earlier from the archive's Recoverable Items: "
                                + ", ".join(f"+{d}d {n}" for d, n in counts)))
            continue
        if tags is None or policies is None:
            sys.exit("the store has mailboxes with a retention policy but no stored tags or policies")
        for t in tags:
            t["id"] = as_uuid(t["retention_id"])
        policy = next((p for p in policies if same(p["guid"], row[0])), None)
        if not policy:
            continue
        opted = []
        row = db.execute("SELECT value FROM account_config WHERE account_id = ? AND key = 'retention.opted_in'",
                         (account,)).fetchone()
        if row:
            try:
                opted = json.loads(row[0]) or []
                assert all("retention_id" in o and "never_delete" in o for o in opted)
            except (ValueError, TypeError, AssertionError):
                out.append((account, None, "skipped: its opted-in tags cannot be read (the assistant skips it too)"))
                continue
        mailbox = load_mailbox(db, account)
        has_default = Tags(mailbox_tags(policy, tags, opted, False)).default_delete_tag(False) is not None
        result, in_archive = {}, {}
        attrs = attrs_of(db, account)
        archive_id = mailbox["archive"]
        archive = load_mailbox(db, archive_id) if archive_id else None
        for days in offsets:
            at = now + timedelta(days=days)
            held, state = on_retention_hold(attrs, at), {}
            old, _, _, guess_old = run_pass(mailbox, policy, tags, opted, False, at, held)
            new, moved, moved_before, guess_new = run_pass(mailbox, policy, tags, opted, True, at, held, state)
            if archive:
                after = archive_after(mailbox, archive, state, moved)
                gone, _, _, guessed = run_pass(after, policy, tags, opted, True, at, held)
                items = {i["id"]: i for v in after["items"].values() for i in v}
                in_archive[days] = (gone, moved, items, guessed,
                                    purged_earlier(db, attrs, attrs_of(db, archive_id), archive_id, at))
            newly = {i: v for i, v in new.items() if i not in old}
            spared = [i for i in old if i not in new]
            result[days] = (newly, spared, guess_old | guess_new, moved, moved - moved_before,
                            moved_before - moved)
        names = {t["id"]: t["name"] for t in tags}
        out.append((account, result, {"default": has_default, "names": names, "archive": bool(archive), "in_archive": in_archive,
                                      "folder_tags": {f["id"]: f["props"]["tag"] for f in mailbox["folders"]},
                                      "item_tags": {i["id"]: i["ret"]["tag"] for v in mailbox["items"].values() for i in v}}))
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("store", help="path of store.db")
    ap.add_argument("--days", default="0,1,30,365", help="evaluate this many days from now (comma separated)")
    ap.add_argument("--now", help=argparse.SUPPRESS)
    ap.add_argument("--ids", action="store_true", help="also list the item ids")
    args = ap.parse_args()
    offsets = [int(x) for x in args.days.split(",")]
    now = parse_time(args.now) if args.now else datetime.now(timezone.utc)
    path = pathlib.Path(args.store).resolve()
    if not path.is_file():
        sys.exit(f"no such file: {path}")
    # SQLite may create the -shm file of a WAL database; owned by root it would stop the server.
    if hasattr(os, "geteuid") and os.geteuid() == 0 and path.stat().st_uid != 0:
        sys.exit("run as the user that owns the store (sudo -u exmail python3 -I ...), not as root")
    db = sqlite3.connect(f"file:{urllib.parse.quote(str(path))}?mode=ro", uri=True, timeout=30)
    db.execute("BEGIN")
    rows = analyse(db, offsets, now)
    db.close()

    print(f"mailboxes with a retention policy: {len(rows)}; evaluated as of {now:%Y-%m-%d %H:%M} UTC")
    totals = {d: 0 for d in offsets}
    moves = {d: [0, 0] for d in offsets}
    archive_totals = {d: 0 for d in offsets}
    purge_totals = {d: 0 for d in offsets}
    for account, result, info in rows:
        if result is None:
            print(f"account {account}: {info}")
            continue
        for d in offsets:
            totals[d] += len(result[d][0])
        if info["archive"]:
            for d in offsets:
                moved, more, fewer = result[d][3:6]
                moves[d][0] += len(moved)
                moves[d][1] += len(more)
                print(f"account {account}: +{d}d moves to the archive {len(moved)} "
                      f"(not moved by the previous build {len(more)}; no longer moved {len(fewer)})")
                if args.ids and more:
                    print("      items:", " ".join(map(str, sorted(more))))
            for d in offsets:
                gone, moved, items, guessed, purged = info["in_archive"][d]
                archive_totals[d] += len(gone)
                purge_totals[d] += purged
                perm = sum(1 for v in gone.values() if v[0] == "PermanentlyDelete")
                own = sum(1 for i, v in gone.items() if items[i]["ret"]["tag"] == v[1])
                line = f"account {account}: +{d}d newly deleted in the archive {len(gone)} " \
                       f"(recoverable {len(gone) - perm}, permanent {perm}; still in the primary mailbox now " \
                       f"{sum(1 for i in gone if i in moved)}; tag already on the item {own}); " \
                       f"destroyed earlier from the archive's Recoverable Items {purged}"
                if guessed:
                    line += f"; {len(guessed)} recurring meetings with a date not recomputed here"
                print(line)
                by_tag = {}
                for v in gone.values():
                    by_tag[v[1]] = by_tag.get(v[1], 0) + 1
                for g, n in sorted(by_tag.items(), key=lambda x: -x[1]):
                    print(f"      tag \"{info['names'].get(g, g)}\": {n}")
                if args.ids and gone:
                    print("      items:", " ".join(map(str, sorted(gone))))
        if not any(result[d][0] or result[d][1] or result[d][2] for d in offsets):
            continue
        print(f"account {account}: default delete tag: {'yes' if info['default'] else 'no'}")
        for d in offsets:
            newly, spared, guessed = result[d][:3]
            perm = sum(1 for v in newly.values() if v[0] == "PermanentlyDelete")
            own = sum(1 for i, v in newly.items() if info["item_tags"].get(i) == v[1])
            line = f"  +{d}d: newly deleted {len(newly)} (recoverable {len(newly) - perm}, permanent {perm}; " \
                   f"tag already on the item {own}, from the folder {len(newly) - own}); no longer deleted {len(spared)}"
            if guessed:
                line += f"; {len(guessed)} recurring meetings with a date not recomputed here"
            print(line)
            by_tag = {}
            for v in newly.values():
                by_tag[v[1]] = by_tag.get(v[1], 0) + 1
            for g, n in sorted(by_tag.items(), key=lambda x: -x[1]):
                print(f"      tag \"{info['names'].get(g, g)}\": {n}")
            if args.ids and newly:
                print("      items:", " ".join(map(str, sorted(newly))))
    print("total newly deleted: " + ", ".join(f"+{d}d {totals[d]}" for d in offsets))
    print("total newly deleted in archives: " + ", ".join(f"+{d}d {archive_totals[d]}" for d in offsets))
    print("total destroyed earlier from archives' Recoverable Items: "
          + ", ".join(f"+{d}d {purge_totals[d]}" for d in offsets))
    print("total moved to archives (of these, not by the previous build): "
          + ", ".join(f"+{d}d {moves[d][0]} ({moves[d][1]})" for d in offsets))


if __name__ == "__main__":
    main()
