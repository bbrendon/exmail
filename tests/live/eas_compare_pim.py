#!/usr/bin/env python3
"""Lab/exmail ActiveSync comparison for the PIM classes (Calendar, Contacts, Tasks, Notes) as iOS and Outlook mobile
see them.  Fixture items are created through EAS itself (Sync Add) on both servers, read back with Sync (14.1 and 16.1)
and removed again (Sync Delete, DeletesAsMoves=0); the decoded documents are compared element by element, in order.
Only the lab test account reatest1 is used.  Credentials: $EAS_LAB_CREDENTIALS (file "address<TAB>password") or
analysis/raw/lab-credentials.txt; they are never printed.

    tests/e2e/.venv/bin/python tests/live/eas_compare_pim.py [--match text] [--only cal,con,task,note,opt] [--save out.txt]
        [--lab https://192.0.2.104] [--exmail https://127.0.0.1:18443] [--cleanup-lab]

The two sides run one after the other per scenario (the devices are shared between scenarios: the lab allows only a
few more partnerships).  Time stamps, ids and keys are masked.
"""
import argparse
import base64
import difflib
import itertools
import os
import re
import struct
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import eas_compare as C  # noqa: E402
from eas_wbxml import E, El, decode  # noqa: E402

RUN = C.RUN
MASKED = {"ServerId", "SyncKey", "CollectionId", "DateReceived", "Id", "ClientId", "Limit", "ConversationId", "ConversationIndex", "LongId"}
SHAPED = {"DtStamp", "LastModifiedDate", "AppointmentReplyTime", "UID"}  # shown as the shape of the value (format), not the value
SCENARIOS = []


def scn(group, name):
    def deco(fn):
        SCENARIOS.append((group, name, fn))
        return fn
    return deco


def tag(page, name, *kids):
    return E(f"{page}:{name}", *kids)


def Cal(name, *kids):
    return tag("Calendar", name, *kids)


CONTACTS2 = {"CustomerId", "GovernmentId", "IMAddress", "IMAddress2", "IMAddress3", "ManagerName", "CompanyMainPhone", "AccountName", "NickName", "MMS"}


def Con(name, *kids):
    return tag("Contacts2" if name in CONTACTS2 else "Contacts", name, *kids)


def Task(name, *kids):
    return tag("Tasks", name, *kids)


def Note(name, *kids):
    return tag("Notes", name, *kids)


def Body(text, typ="1"):
    return tag("AirSyncBase", "Body", E("Type", typ), E("EstimatedDataSize", str(len(text))), E("Data", text))


def tzblob(bias=480, std_name="Pacific Standard Time", std_bias=0, dst_name="Pacific Daylight Time", dst_bias=-60,
           std_date=(0, 11, 0, 1, 2, 0, 0, 0), dst_date=(0, 3, 0, 2, 2, 0, 0, 0)):
    def name(n):
        return n.encode("utf-16-le").ljust(64, b"\0")
    return (struct.pack("<l", bias) + name(std_name) + struct.pack("<8H", *std_date) + struct.pack("<l", std_bias)
            + name(dst_name) + struct.pack("<8H", *dst_date) + struct.pack("<l", dst_bias))


TZ_PACIFIC = base64.b64encode(tzblob()).decode()


# --------------------------------------------------------------------------------------------- rendering

def tzdecode(b64):
    b = base64.b64decode(b64)
    if len(b) != 172:
        return f"<{len(b)} bytes>"
    nm = lambda x: x.decode("utf-16-le").split("\0")[0]  # noqa: E731
    return (f"bias={struct.unpack('<l', b[:4])[0]} std={nm(b[4:68])!r}{struct.unpack('<8H', b[68:84])}/{struct.unpack('<l', b[84:88])[0]}"
            f" dst={nm(b[88:152])!r}{struct.unpack('<8H', b[152:168])}/{struct.unpack('<l', b[168:172])[0]}")


def render(el, depth=0, out=None, mask=MASKED, sort_adds=False):
    out = [] if out is None else out
    kids = [c for c in el.children if isinstance(c, El)]
    pad = "  " * depth
    t = el.text
    if isinstance(t, bytes):
        t = f"<{len(t)} bytes>"
    if not kids:
        if t in (None, ""):
            out.append(f"{pad}{el.tag}/")
        elif el.tag in mask:
            out.append(f"{pad}{el.tag}=#")
        elif el.tag in SHAPED:
            out.append(f"{pad}{el.tag}=" + ("<uid>" if el.tag == "UID" else re.sub(r"\d", "9", str(t))))
        elif el.tag == "TimeZone" and len(str(t)) > 200:
            out.append(f"{pad}{el.tag}={tzdecode(str(t))}")
        else:
            out.append(f"{pad}{el.tag}={str(t)!r}")
        return out
    out.append(f"{pad}{el.tag}")
    kids2 = kids
    if sort_adds and el.tag == "Commands":
        kids2 = sorted(kids, key=lambda k: (k.find("ApplicationData").get("Subject", "") if k.find("ApplicationData") is not None else ""))
    for k in kids2:
        render(k, depth + 1, out, mask, sort_adds)
    return out


class Side:
    """One server, the devices for the two protocol versions, and the server ids created (for cleanup)."""

    def __init__(self, ep):
        self.ep = ep
        # Two fixed device ids (the lab allows few partnerships); remove them with eas_compare.py --cleanup-only
        self.dev = {v: f"{C.DEVICE_PREFIX}7777P{v.replace('.', '')}" for v in ("14.1", "16.1")}
        self.folders = {}
        self.created = {}  # (ver, cid) -> [server ids]

    def ids(self, ver):
        if ver not in self.folders:
            self.folders[ver] = C.folder_ids(self.ep, self.dev[ver], ver)
        return self.folders[ver]

    def req(self, ver, cmd, body):
        return self.ep.request(cmd, body, ver=ver, device=self.dev[ver])

    def reset(self, ver, cid, *opts):
        r = self.req(ver, "Sync", sync_doc("0", cid, *opts))
        d = decode(r.content) if r.content else None
        if d is not None and d.get("Status") == "12":  # hierarchy changed: FolderSync again, then retry
            self.folders.pop(ver, None)
            self.ids(ver)
            r = self.req(ver, "Sync", sync_doc("0", cid, *opts))
            d = decode(r.content) if r.content else None
        if d is None or d.find("Collections") is None:
            raise RuntimeError(f"reset: HTTP {r.status_code} {d.dump() if d is not None else ''}")
        return d.find("Collections").find("Collection").get("SyncKey")


def sync_doc(key, cid, *extra, commands=None, getchanges=None, window=None, deletes_as_moves=None, conflict=None, opts_first=True):
    kids = [E("SyncKey", key), E("CollectionId", cid)]
    if deletes_as_moves is not None:
        kids.append(E("DeletesAsMoves", deletes_as_moves))
    if getchanges is not None:
        kids.append(E("GetChanges", *([getchanges] if getchanges != "" else [])))
    if window is not None:
        kids.append(E("WindowSize", str(window)))
    kids.extend(extra)
    if commands is not None:
        kids.append(E("Commands", *commands))
    return E("AirSync:Sync", E("Collections", E("AirSync:Collection", *kids)))


def class_name(cls):
    return {"Calendar": "Calendar", "Contacts": "Contacts", "Tasks": "Tasks", "Notes": "Notes"}[cls]


FOLDER = {"Calendar": "Calendar", "Contacts": "Contacts", "Tasks": "Tasks", "Notes": "Notes"}


def bodyprefs(ver, *types):
    return [tag("AirSyncBase", "BodyPreference", E("Type", t), E("TruncationSize", "512")) if False else tag("AirSyncBase", "BodyPreference", E("Type", t)) for t in types]


def options(cls, ver, filt=None, prefs=("1",), extra=()):
    kids = []
    if filt is not None:
        kids.append(E("FilterType", filt))
    kids.append(E("Class", cls)) if ver.startswith("1") and False else None
    for t in prefs:
        kids.append(tag("AirSyncBase", "BodyPreference", E("Type", t)))
    kids.extend(extra)
    return E("Options", *kids)


def add_cmd(cid_client, app_data):
    return E("Add", E("ClientId", cid_client), E("ApplicationData", *app_data))


def create_and_read(side, cls, ver, fixtures, opts=None, prefs=("1",), after=None, filt=None, also_read=(), raw=False):
    """Adds the fixtures (name -> list of ApplicationData children), prints the Add response and the items read back."""
    out = []
    cid = side.ids(ver)[FOLDER[cls]]
    key = side.reset(ver, cid)
    cmds = [add_cmd(f"c{RUN}x{next(_CLIENT_IDS)}", ad if raw else _for_version(ad, ver)) for i, (n, ad) in enumerate(fixtures)]
    r = side.req(ver, "Sync", sync_doc(key, cid, commands=cmds, deletes_as_moves="0", getchanges="0"))
    d = decode(r.content) if r.content else None
    out.append(f"== add response {r.status_code}")
    sids = []
    if d is not None:
        _only_mine(d)
        out.extend(render(d))
        sids = _collect(d, "ServerId")
    side.created.setdefault((ver, cid), []).extend(sids)
    # read back with a fresh key
    key = side.reset(ver, cid)
    o = opts if opts is not None else options(cls, ver, filt, prefs)
    r = side.req(ver, "Sync", sync_doc(key, cid, o, getchanges=""))
    out.append(f"== read back {r.status_code}")
    if r.content:
        d = decode(r.content)
        _only_mine(d)
        out.extend(render(d, sort_adds=True))
        key = d.find("Collections").find("Collection").get("SyncKey") if d.find("Collections") is not None else None
    for rv in also_read:  # the same items as another protocol version shows them
        rcid = side.ids(rv)[FOLDER[cls]]
        rkey = side.reset(rv, rcid)
        r = side.req(rv, "Sync", sync_doc(rkey, rcid, options(cls, rv, filt, prefs), getchanges=""))
        out.append(f"== read back as {rv} {r.status_code}")
        if r.content:
            d = decode(r.content)
            _only_mine(d)
            out.extend(render(d, sort_adds=True))
    if after is not None and key:
        out.extend(after(side, cls, ver, cid, key, sids))
    return out


def _for_version(ad, ver):
    """16.x clients send the location as AirSyncBase:Location, 14.x as Calendar:Location."""
    if not ver.startswith("16"):
        return ad
    out = []
    for x in ad:
        if x.name in ("Calendar:UID", "Calendar:DtStamp"):
            continue  # the lab answers Status 6 for them at 16.x (the server assigns both)
        if x.name == "AirSyncBase:Body":
            x = tag("AirSyncBase", "Body", *[k for k in x.children if k.name != "EstimatedDataSize"])
        out.append(tag("AirSyncBase", "Location", E("DisplayName", x.text)) if x.name == "Calendar:Location" else x)
    return out


def _only_mine(d):
    """Drops the items of other runs/tests from a Sync answer (the lab mailbox holds more than the fixtures)."""
    for c in d.children:
        if isinstance(c, El):
            if c.tag == "Commands":
                c.children = [k for k in c.children if not (isinstance(k, El) and k.tag == "Add" and f"PIM{RUN}" not in " ".join(_texts(k)))]
            else:
                _only_mine(c)


def _collect(el, name, acc=None):
    acc = [] if acc is None else acc
    for c in el.children:
        if isinstance(c, El):
            if c.tag == name and c.text and c.text not in acc:
                acc.append(c.text)
            _collect(c, name, acc)
    return acc


def cleanup(side):
    for (ver, cid), sids in side.created.items():
        if not sids:
            continue
        key = side.reset(ver, cid)
        side.req(ver, "Sync", sync_doc(key, cid, E("Options"), getchanges=""))  # initial download so deletes are valid
        r = side.req(ver, "Sync", sync_doc(key, cid, getchanges="0", deletes_as_moves="0"))
        d = decode(r.content) if r.content else None
        key = d.find("Collections").find("Collection").get("SyncKey") if d is not None and d.find("Collections") is not None else key
        # delete everything left that this run created (matched by Subject prefix PIM<RUN> / FileAs)
        ours = []
        r = side.req(ver, "Sync", sync_doc("0", cid))
        k0 = decode(r.content).find("Collections").find("Collection").get("SyncKey")
        r = side.req(ver, "Sync", sync_doc(k0, cid, E("Options"), getchanges=""))
        if not r.content:
            continue
        d = decode(r.content)
        k1 = d.find("Collections").find("Collection").get("SyncKey")
        for a in d.find("Collections").find("Collection").find("Commands").find_all("Add") if d.find("Collections").find("Collection").find("Commands") is not None else []:
            txt = " ".join(str(x) for x in _texts(a))
            if re.search(r"PIM\d{5} |uid-\d{5}-", txt):
                ours.append(a.get("ServerId"))
        if ours:
            side.req(ver, "Sync", sync_doc(k1, cid, deletes_as_moves="0", commands=[E("Delete", E("ServerId", s)) for s in ours]))
    side.created.clear()


def _texts(el):
    for c in el.children:
        if isinstance(c, El):
            yield from _texts(c)
        elif isinstance(c, str):
            yield c


_CLIENT_IDS = itertools.count(1)


def N(s):
    return f"PIM{RUN} {s}"


# --------------------------------------------------------------------------------------------- calendar

def base_appt(name, start="20261215T150000Z", end="20261215T160000Z", **kw):
    ad = [Cal("TimeZone", TZ_PACIFIC), Cal("DtStamp", "20261201T100000Z"), Cal("StartTime", start), Cal("EndTime", end),
          Cal("Subject", N(name)), Cal("UID", f"uid-{RUN}-{name.replace(' ', '')}"), Cal("Location", "Room 1"),
          Cal("AllDayEvent", "0"), Cal("BusyStatus", "2"), Cal("Sensitivity", "0"), Cal("Reminder", "15"), Cal("MeetingStatus", "0")]
    return ad


def appt_fixtures():
    fx = []
    ad = base_appt("single")
    ad.append(Body("hello body"))
    fx.append(("single", ad))
    ad = base_appt("categories", ) + [tag("Calendar", "Categories", E("Category", "Red"), E("Category", "Blue"))]
    fx.append(("categories", ad))
    ad = [Cal("TimeZone", TZ_PACIFIC), Cal("DtStamp", "20261201T100000Z"), Cal("StartTime", "20261220T080000Z"), Cal("EndTime", "20261221T080000Z"),
          Cal("Subject", N("allday")), Cal("UID", f"uid-{RUN}-allday"), Cal("AllDayEvent", "1"), Cal("BusyStatus", "0"), Cal("Sensitivity", "1")]
    fx.append(("allday", ad))
    ad = [Cal("TimeZone", TZ_PACIFIC), Cal("DtStamp", "20261201T100000Z"), Cal("StartTime", "20261220T000000Z"), Cal("EndTime", "20261221T000000Z"),
          Cal("Subject", N("allday utc")), Cal("UID", f"uid-{RUN}-alldayu"), Cal("AllDayEvent", "1"), Cal("BusyStatus", "0"), Cal("Sensitivity", "1")]
    fx.append(("allday utc", ad))
    return fx


@scn("cal", "calendar single/allday")
def _(side, ver):
    return create_and_read(side, "Calendar", ver, appt_fixtures())


def rec(typ, **kw):
    kids = [Cal("Type", str(typ))]
    for k, v in kw.items():
        kids.append(Cal(k, str(v)))
    return tag("Calendar", "Recurrence", *kids)


@scn("cal", "calendar recurrence")
def _(side, ver):
    fx = []
    pats = [
        ("daily until", rec(0, Interval=2, Until="20270101T000000Z")),
        ("daily occ", rec(0, Interval=1, Occurrences=5)),
        ("weekly", rec(1, Interval=1, DayOfWeek=10, Occurrences=6)),
        ("weekly forever", rec(1, Interval=2, DayOfWeek=2, FirstDayOfWeek=0)),
        ("monthly", rec(2, Interval=1, DayOfMonth=15, Until="20271201T000000Z")),
        ("monthly nth", rec(3, Interval=1, WeekOfMonth=2, DayOfWeek=4, Occurrences=4)),
        ("monthly last", rec(3, Interval=3, WeekOfMonth=5, DayOfWeek=62)),
        ("yearly", rec(5, Interval=1, DayOfMonth=15, MonthOfYear=12)),
        ("yearly nth", rec(6, Interval=1, WeekOfMonth=3, DayOfWeek=2, MonthOfYear=11, Occurrences=3)),
    ]
    for n, r in pats:
        ad = base_appt(n)
        ad.append(r)
        fx.append((n, ad))
    return create_and_read(side, "Calendar", ver, fx)


@scn("cal", "calendar recurrence exceptions")
def _(side, ver):
    ad = base_appt("exc")
    ad.append(rec(0, Interval=1, Occurrences=6))
    ad.append(tag("Calendar", "Exceptions",
                  Cal("Exception", Cal("Deleted", "1"), Cal("ExceptionStartTime", "20261216T150000Z")),
                  Cal("Exception", Cal("Deleted", "0"), Cal("ExceptionStartTime", "20261217T150000Z"), Cal("StartTime", "20261217T170000Z"),
                      Cal("EndTime", "20261217T180000Z"), Cal("Subject", N("exc changed")), Cal("Location", "Elsewhere"),
                      Cal("Reminder", "30"), Cal("BusyStatus", "1"))))
    if ver != "14.1":
        return ["(created through 14.1: the lab answers Status 6 to Exceptions and UID in an Add at 16.x; see the 14.1 run)"]
    return create_and_read(side, "Calendar", ver, [("exc", ad)], also_read=("16.1",))


@scn("cal", "calendar location 16.x")
def _(side, ver):
    ad = base_appt("loc")
    ad = [x for x in ad if x.tag != "Location"]
    if ver.startswith("16"):
        ad.append(tag("AirSyncBase", "Location", E("DisplayName", "Cafe Nero"), E("Annotation", "ann"), E("Street", "1 Main St"), E("City", "Town"),
                      E("State", "WA"), E("Country", "US"), E("PostalCode", "98001"), E("Latitude", "47.5"), E("Longitude", "-122.3")))
    else:
        ad.append(Cal("Location", "Cafe Nero, 1 Main St"))
    return create_and_read(side, "Calendar", ver, [("loc", ad)])


@scn("cal", "calendar body types")
def _(side, ver):
    ad = base_appt("bodyhtml")
    ad.append(Body("<html><body><b>bold</b> text</body></html>", "2"))
    fx = [("bodyhtml", ad)]
    ad2 = base_appt("bodynone")
    out = create_and_read(side, "Calendar", ver, fx, prefs=("2",))
    return out


@scn("cal", "calendar body prefs truncated")
def _(side, ver):
    ad = base_appt("longbody")
    ad.append(Body("x" * 600))
    opts = E("Options", tag("AirSyncBase", "BodyPreference", E("Type", "1"), E("TruncationSize", "100")))
    return create_and_read(side, "Calendar", ver, [("longbody", ad)], opts=opts)


@scn("cal", "calendar no body preference")
def _(side, ver):
    ad = base_appt("nopref")
    ad.append(Body("some text"))
    return create_and_read(side, "Calendar", ver, [("nopref", ad)], opts=E("Options"))


# --------------------------------------------------------------------------------------------- contacts

def contact_ad(name, **kw):
    return [Con("FileAs", N(name)), Con("FirstName", "Anna"), Con("LastName", N(name)), Con("Email1Address", "anna@example.com")]


@scn("con", "contact fields")
def _(side, ver):
    ad = [Con("FileAs", N("full")), Con("FirstName", "Anna"), Con("MiddleName", "B"), Con("LastName", N("full")), Con("Suffix", "Jr"),
          Con("Title", "Dr"), Con("Email1Address", "anna@example.com"), Con("Email2Address", "\"Anna Two\" <anna2@example.com>"),
          Con("Email3Address", "Anna Three <anna3@example.com>"),
          Con("MobilePhoneNumber", "+1 555 0100"), Con("HomePhoneNumber", "555 0101"), Con("Home2PhoneNumber", "555 0102"),
          Con("BusinessPhoneNumber", "555 0103"), Con("Business2PhoneNumber", "555 0104"), Con("BusinessFaxNumber", "555 0105"),
          Con("HomeFaxNumber", "555 0106"), Con("PagerNumber", "555 0107"), Con("CarPhoneNumber", "555 0108"), Con("RadioPhoneNumber", "555 0109"),
          Con("AssistantPhoneNumber", "555 0110"), Con("CompanyMainPhone", "555 0111"),
          Con("CompanyName", "Contoso"), Con("Department", "R&D"), Con("JobTitle", "Engineer"), Con("OfficeLocation", "B1"),
          Con("AssistantName", "Bob"), Con("ManagerName", "Carl"), Con("Spouse", "Dina"), Con("NickName", "Annie"),
          Con("HomeAddressStreet", "1 Home St"), Con("HomeAddressCity", "Town"), Con("HomeAddressState", "WA"), Con("HomeAddressPostalCode", "98001"), Con("HomeAddressCountry", "US"),
          Con("BusinessAddressStreet", "2 Work St"), Con("BusinessAddressCity", "City"), Con("BusinessAddressState", "OR"), Con("BusinessAddressPostalCode", "97001"), Con("BusinessAddressCountry", "US"),
          Con("OtherAddressStreet", "3 Other"), Con("OtherAddressCity", "X"), Con("OtherAddressState", "CA"), Con("OtherAddressPostalCode", "90001"), Con("OtherAddressCountry", "US"),
          Con("WebPage", "http://example.com"), Con("IMAddress", "anna@im"), Con("IMAddress2", "anna2@im"), Con("IMAddress3", "anna3@im"),
          Con("CustomerId", "C1"), Con("GovernmentId", "G1"), Con("AccountName", "A1"), Con("YomiFirstName", "yf"), Con("YomiLastName", "yl"), Con("YomiCompanyName", "yc"),
          
          tag("Contacts", "Categories", E("Category", "Red"), E("Category", "Blue")),
          tag("Contacts", "Children", E("Child", "Kid1"), E("Child", "Kid2")),
          Con("Birthday", "1980-01-02T00:00:00.000Z"), Con("Anniversary", "2010-03-04T00:00:00.000Z"), Body("contact notes")]
    return create_and_read(side, "Contacts", ver, [("full", ad)])


@scn("con", "contact dates picture")
def _(side, ver):
    png = base64.b64encode(bytes.fromhex("89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c6360000002000001e221bc330000000049454e44ae426082")).decode()
    fx = []
    fx.append(("bday-noon", [Con("FileAs", N("bday-noon")), Con("LastName", N("bday-noon")), Con("Birthday", "1980-01-02T12:00:00.000Z"), Con("Anniversary", "2010-03-04T23:30:00.000Z")]))
    fx.append(("bday-midnight", [Con("FileAs", N("bday-midnight")), Con("LastName", N("bday-midnight")), Con("Birthday", "1980-01-02T00:00:00.000Z")]))
    fx.append(("pic", [Con("FileAs", N("pic")), Con("LastName", N("pic")), Con("Picture", png)]))
    fx.append(("email-only", [Con("LastName", N("email-only")), Con("Email1Address", "x@example.com")]))
    fx.append(("onlyfirst", [Con("FirstName", N("onlyfirst"))]))
    fx.append(("company", [Con("CompanyName", N("company"))]))
    return create_and_read(side, "Contacts", ver, fx)


# --------------------------------------------------------------------------------------------- tasks

@scn("task", "tasks")
def _(side, ver):
    fx = []
    fx.append(("simple", [Task("Subject", N("simple")), Task("Importance", "2"), Task("Sensitivity", "0"), Task("Complete", "0"),
                          Task("StartDate", "2026-12-10T00:00:00.000Z"), Task("UtcStartDate", "2026-12-10T08:00:00.000Z"),
                          Task("DueDate", "2026-12-15T00:00:00.000Z"), Task("UtcDueDate", "2026-12-15T08:00:00.000Z"),
                          Task("ReminderSet", "1"), Task("ReminderTime", "2026-12-15T06:00:00.000Z"), Body("task body")]))
    fx.append(("done", [Task("Subject", N("done")), Task("Complete", "1"), Task("DateCompleted", "2026-12-05T12:00:00.000Z"), Task("Importance", "0")]))
    fx.append(("cats", [Task("Subject", N("cats")), tag("Tasks", "Categories", E("Category", "A"), E("Category", "B")), Task("Importance", "1")]))
    fx.append(("recur", [Task("Subject", N("recur")), Task("StartDate", "2026-12-10T00:00:00.000Z"), Task("UtcStartDate", "2026-12-10T08:00:00.000Z"),
                         Task("DueDate", "2026-12-10T00:00:00.000Z"), Task("UtcDueDate", "2026-12-10T08:00:00.000Z"),
                         tag("Tasks", "Recurrence", Task("Start", "2026-12-10T08:00:00.000Z"), Task("Type", "0"), Task("Interval", "1"), Task("Occurrences", "5"), Task("Regenerate", "0"), Task("DeadOccur", "0")),
                         ]))
    fx.append(("recur regen", [Task("Subject", N("recur regen")), Task("StartDate", "2026-12-10T00:00:00.000Z"), Task("UtcStartDate", "2026-12-10T08:00:00.000Z"),
                               Task("DueDate", "2026-12-10T00:00:00.000Z"), Task("UtcDueDate", "2026-12-10T08:00:00.000Z"),
                               tag("Tasks", "Recurrence", Task("Start", "2026-12-10T08:00:00.000Z"), Task("Type", "1"), Task("Interval", "1"), Task("Regenerate", "1"), Task("DeadOccur", "0")),
                               ]))
    return create_and_read(side, "Tasks", ver, fx)


# --------------------------------------------------------------------------------------------- notes

@scn("note", "notes")
def _(side, ver):
    fx = [("n1", [Note("Subject", N("n1")), Note("MessageClass", "IPM.StickyNote"), Body("note text\r\nline 2"), tag("Notes", "Categories", E("Category", "Yellow"))]),
          ("n2", [Note("Subject", N("n2")), Note("MessageClass", "IPM.StickyNote")])]
    return create_and_read(side, "Notes", ver, fx)



# --------------------------------------------------------------------------------------------- rejected input

def add_each(side, cls, ver, cases):
    """One Add per case, as sent (no 16.x adaption); the answer shows the Status and, for the lab, what is accepted."""
    out = []
    cid = side.ids(ver)[FOLDER[cls]]
    for name, ad in cases:
        key = side.reset(ver, cid)
        r = side.req(ver, "Sync", sync_doc(key, cid, commands=[add_cmd(f"c{RUN}x{next(_CLIENT_IDS)}", ad)], deletes_as_moves="0", getchanges="0"))
        d = decode(r.content) if r.content else None
        if d is None:
            out.append(f"{name}: HTTP {r.status_code} empty")
            continue
        sids = _collect(d, "ServerId")
        side.created.setdefault((ver, cid), []).extend(sids)
        out.append(f"{name}: " + " | ".join(l.strip() for l in render(d) if l.strip().startswith(("Status", "UID", "ClientUid"))))
    return out


@scn("rej", "calendar rejected input")
def _(side, ver):
    b = [Cal("TimeZone", TZ_PACIFIC), Cal("StartTime", "20261215T150000Z"), Cal("EndTime", "20261215T160000Z"), Cal("Subject", N("rej"))]
    return add_each(side, "Calendar", ver, [
        ("plain", b), ("uid", b + [Cal("UID", "u1")]), ("dtstamp", b + [Cal("DtStamp", "20261201T100000Z")]),
        ("clientuid", b + [Cal("ClientUid", "cu1")]), ("body with EstimatedDataSize", b + [Body("x")]),
        ("body without EstimatedDataSize", b + [tag("AirSyncBase", "Body", E("Type", "1"), E("Data", "x"))]),
        ("exceptions", b + [rec(0, Interval=1, Occurrences=3), tag("Calendar", "Exceptions", Cal("Exception", Cal("Deleted", "1"), Cal("ExceptionStartTime", "20261216T150000Z")))]),
        ("no start", [x for x in b if x.name != "Calendar:StartTime"]), ("no end", [x for x in b if x.name != "Calendar:EndTime"]),
        ("end before start", [Cal("TimeZone", TZ_PACIFIC), Cal("StartTime", "20261215T150000Z"), Cal("EndTime", "20261215T140000Z"), Cal("Subject", N("rej"))]),
        ("no timezone", [x for x in b if x.name != "Calendar:TimeZone"]),
        ("bad date", [Cal("TimeZone", TZ_PACIFIC), Cal("StartTime", "2026-12-15T15:00:00.000Z"), Cal("EndTime", "20261215T160000Z"), Cal("Subject", N("rej"))]),
        ("busystatus 9", b + [Cal("BusyStatus", "9")]), ("sensitivity 7", b + [Cal("Sensitivity", "7")]),
    ])


@scn("rej", "task rejected input")
def _(side, ver):
    S = Task("Subject", N("rej"))
    return add_each(side, "Tasks", ver, [
        ("plain", [S]), ("compact start", [S, Task("StartDate", "20261210T000000Z"), Task("UtcStartDate", "20261210T080000Z")]),
        ("start without utc", [S, Task("StartDate", "2026-12-10T00:00:00.000Z")]), ("utc start without start", [S, Task("UtcStartDate", "2026-12-10T08:00:00.000Z")]),
        ("start after due", [S, Task("StartDate", "2026-12-11T00:00:00.000Z"), Task("UtcStartDate", "2026-12-11T08:00:00.000Z"),
                             Task("DueDate", "2026-12-10T00:00:00.000Z"), Task("UtcDueDate", "2026-12-10T08:00:00.000Z")]),
        ("complete without date", [S, Task("Complete", "1")]), ("date without complete", [S, Task("DateCompleted", "2026-12-05T12:00:00.000Z")]),
        ("complete=1 + date", [S, Task("Complete", "1"), Task("DateCompleted", "2026-12-05T12:00:00.000Z")]),
        ("regenerate with DayOfWeek", [S, Task("StartDate", "2026-12-10T00:00:00.000Z"), Task("UtcStartDate", "2026-12-10T08:00:00.000Z"),
                                       tag("Tasks", "Recurrence", Task("Start", "2026-12-10T00:00:00.000Z"), Task("Type", "1"), Task("Interval", "1"), Task("DayOfWeek", "2"), Task("Regenerate", "1"), Task("DeadOccur", "0"))]),
        ("recurrence without start date", [S, tag("Tasks", "Recurrence", Task("Start", "2026-12-10T00:00:00.000Z"), Task("Type", "0"), Task("Interval", "1"), Task("Regenerate", "0"), Task("DeadOccur", "0"))]),
        ("importance 5", [S, Task("Importance", "5")]), ("reminderset=1 no time", [S, Task("ReminderSet", "1")]),
    ])


@scn("rej", "contact rejected input")
def _(side, ver):
    L = Con("LastName", N("rej"))
    return add_each(side, "Contacts", ver, [
        ("plain", [L]), ("compact birthday", [L, Con("Birthday", "19800102T000000Z")]), ("iso birthday", [L, Con("Birthday", "1980-01-02T00:00:00.000Z")]),
        ("alias", [L, Con("Alias", "a")]), ("weightedrank", [L, Con("WeightedRank", "5")]),
        ("bad picture", [L, Con("Picture", "!!!notbase64")]),
        ("email without @", [L, Con("Email1Address", "nobody")]),
    ])


# --------------------------------------------------------------------------------------------- sync change / ghosting

def supported_el(names, cls="Calendar"):
    """<Supported> of a key-0 Sync: the elements the client does not ghost (local names, as sent by the device)."""
    return E("Supported", *[E(n if ":" in n else cls + ":" + n) for n in names]) if names is not None else None


def _only_text(d, text):
    """Keeps only the Adds mentioning text (server ids are not stable across sync chains at the lab)."""
    for c in d.children:
        if isinstance(c, El):
            if c.tag == "Commands":
                c.children = [k for k in c.children if not (isinstance(k, El) and k.tag == "Add" and text not in " ".join(_texts(k)))]
            else:
                _only_text(c, text)


SUBJ_TAG = {"Calendar": ("Calendar", "Subject"), "Contacts": ("Contacts", "FileAs"), "Tasks": ("Tasks", "Subject"), "Notes": ("Notes", "Subject")}


def change_flow(side, cls, ver, base, steps, prefs=("1",)):
    """For every step: a fresh sync chain (with the step's Supported list), Add `base`, send the step's Change, read the item back
    with a fresh chain.  A step is (label, change_children, supported_names|None[, extra]); change_children are given as for an
    Add (14.x spelling, adapted for 16.x); a Subject/FileAs element with the text SAME becomes the item's own.  The answer to
    the Change and the item as stored are printed."""
    out = []
    cid = side.ids(ver)[FOLDER[cls]]
    st = SUBJ_TAG[cls]
    for label, change, sup, *rest in steps:
        extra = rest[0] if rest else {}
        base_ad = [tag(*st, N(f"chg {label}")) if x.name == ":".join(st) else (Cal("UID", f"uid-{RUN}-{label.replace(' ', '')}") if x.name == "Calendar:UID" else x) for x in base]
        try:
            key = side.reset(ver, cid, *([supported_el(sup, cls)] if sup is not None else []))
        except RuntimeError as e:
            out.append(f"== [{label}] {e}")
            continue
        r = side.req(ver, "Sync", sync_doc(key, cid, commands=[add_cmd(f"c{RUN}x{next(_CLIENT_IDS)}", _for_version(base_ad, ver))], deletes_as_moves="0", getchanges="0"))
        d = decode(r.content) if r.content else None
        sids = _collect(d, "ServerId") if d is not None else []
        side.created.setdefault((ver, cid), []).extend(sids)
        out.append(f"== [{label}] add {r.status_code} " + (" ".join(l.strip() for l in render(d) if l.strip().startswith("Status")) if d is not None else ""))
        if not sids:
            continue
        key = d.find("Collections").find("Collection").get("SyncKey")
        ch = [tag(*st, N(f"chg {label}")) if (x.name == ":".join(st) and x.text == "SAME") else x for x in change]
        kids = [E("ServerId", sids[0])]
        if "instance" in extra:
            kids.append(E("InstanceId", extra["instance"]))
        kids.append(E("ApplicationData", *(ch if extra.get("raw") else _for_version(ch, ver))))
        r = side.req(ver, "Sync", sync_doc(key, cid, commands=[E("Change", *kids)], deletes_as_moves="0", getchanges="0"))
        d = decode(r.content) if r.content else None
        out.append(f"== change {r.status_code}")
        if d is not None:
            out.extend(render(d))
        key = side.reset(ver, cid)
        r = side.req(ver, "Sync", sync_doc(key, cid, options(cls, ver, None, prefs), getchanges=""))
        if r.content:
            d = decode(r.content)
            _only_text(d, N(f"chg {label}"))
            out.extend(render(d, sort_adds=True))
        try:
            cleanup(side)
        except Exception as e:  # noqa: BLE001
            out.append(f"cleanup failed {e}")
    return out


def chg_cal_base():
    ad = base_appt("x")
    ad += [Body("original body"), tag("Calendar", "Categories", E("Category", "Red"), E("Category", "Blue")), rec(0, Interval=1, Occurrences=6)]
    return ad


CAL_TAGS = ["TimeZone", "AllDayEvent", "BusyStatus", "OrganizerName", "OrganizerEmail", "DtStamp", "EndTime", "Location", "Reminder",
            "Sensitivity", "Subject", "StartTime", "UID", "Attendees", "Categories", "Recurrence", "Exceptions", "MeetingStatus"]


@scn("chg", "calendar change ghosting")
def _(side, ver):
    cal_min = [Cal("StartTime", "20261215T150000Z"), Cal("EndTime", "20261215T160000Z"), Cal("Subject", "SAME")]
    steps = [
        ("no supported subject only", [Cal("Subject", "SAME")], None),
        ("no supported times", cal_min, None),
        ("no supported loc reminder", cal_min + [Cal("Location", "New room")], None),
        ("supported all", cal_min, CAL_TAGS),
        ("supported loc reminder", cal_min, ["Location", "Reminder"]),
        ("supported categories", cal_min, ["Categories", "Recurrence"]),
        ("supported subject only", [Cal("Subject", "SAME")], ["Subject"]),
        ("body only", [Cal("Subject", "SAME"), Body("new body")], None),
        ("empty tags", cal_min + [Cal("Location"), Cal("Reminder"), tag("Calendar", "Categories")], None),
        ("recurrence empty", cal_min + [tag("Calendar", "Recurrence")], None),
        ("tz only", [Cal("TimeZone", TZ_PACIFIC), Cal("Subject", "SAME")], None),
        ("allday flip", cal_min + [Cal("AllDayEvent", "1")], None),
    ]
    if ver.startswith("16"):
        steps = [s for s in steps if s[2] is None]
    return change_flow(side, "Calendar", ver, chg_cal_base(), steps)


def chg_con_base():
    png = base64.b64encode(bytes.fromhex("89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c6360000002000001e221bc330000000049454e44ae426082")).decode()
    return [Con("FileAs", N("x")), Con("FirstName", "Anna"), Con("LastName", "Base"), Con("Email1Address", "anna@example.com"),
            Con("MobilePhoneNumber", "555 0100"), Con("CompanyName", "Contoso"), Con("JobTitle", "Engineer"), Con("HomeAddressCity", "Town"),
            Con("HomeAddressStreet", "1 Home St"), Con("Birthday", "1980-01-02T00:00:00.000Z"), Con("NickName", "Annie"), Con("IMAddress", "anna@im"),
            tag("Contacts", "Categories", E("Category", "Red"), E("Category", "Blue")), tag("Contacts", "Children", E("Child", "Kid1")),
            Con("Picture", png), Body("contact notes")]


@scn("chg", "contact change ghosting")
def _(side, ver):
    fa = Con("FileAs", "SAME")
    steps = [
        ("no supported last name only", [fa, Con("LastName", "Changed")], None),
        ("no supported fileas only", [fa], None),
        ("supported phone email", [fa, Con("LastName", "Changed")], ["Contacts:MobilePhoneNumber", "Contacts:Email1Address"]),
        ("supported contacts2", [fa, Con("LastName", "Changed")], ["Contacts2:IMAddress", "Contacts2:NickName", "Contacts:Categories"]),
        ("supported empty list", [fa, Con("LastName", "Changed")], []),
        ("supported bad namespace", [fa], ["Calendar:Subject"]),
        ("supported dup", [fa], ["Contacts:FirstName", "Contacts:FirstName"]),
        ("empty tags", [fa, Con("FirstName"), Con("MobilePhoneNumber"), tag("Contacts", "Categories"), tag("Contacts", "Children"), Con("Picture"), Con("Birthday")], None),
        ("body empty", [fa, Con("LastName", "Changed"), tag("AirSyncBase", "Body")], None),
    ]
    return change_flow(side, "Contacts", ver, chg_con_base(), steps)


def chg_task_base():
    return [Task("Subject", N("x")), Task("Importance", "2"), Task("Sensitivity", "1"), Task("Complete", "0"),
            Task("StartDate", "2026-12-10T00:00:00.000Z"), Task("UtcStartDate", "2026-12-10T08:00:00.000Z"),
            Task("DueDate", "2026-12-15T00:00:00.000Z"), Task("UtcDueDate", "2026-12-15T08:00:00.000Z"),
            Task("ReminderSet", "1"), Task("ReminderTime", "2026-12-15T06:00:00.000Z"),
            tag("Tasks", "Categories", E("Category", "A"), E("Category", "B")), Body("task body")]


@scn("chg", "task change ghosting")
def _(side, ver):
    sj = Task("Subject", "SAME")
    steps = [
        ("no supported subject only", [sj], None),
        ("importance", [sj, Task("Importance", "0")], None),
        ("dates", [sj, Task("StartDate", "2026-12-11T00:00:00.000Z"), Task("UtcStartDate", "2026-12-11T08:00:00.000Z"),
                   Task("DueDate", "2026-12-16T00:00:00.000Z"), Task("UtcDueDate", "2026-12-16T08:00:00.000Z")], None),
        ("complete", [sj, Task("Complete", "1"), Task("DateCompleted", "2026-12-05T12:00:00.000Z")], None),
        ("supported tasks", [sj], ["Tasks:Importance"]),
        ("empty tags", [sj, Task("Importance"), Task("ReminderSet"), Task("ReminderTime"), tag("Tasks", "Categories"), Task("StartDate"), Task("UtcStartDate")], None),
    ]
    return change_flow(side, "Tasks", ver, chg_task_base(), steps)


@scn("chg", "note change")
def _(side, ver):
    sj = Note("Subject", "SAME")
    base = [Note("Subject", N("x")), Note("MessageClass", "IPM.StickyNote"), Body("note text"), tag("Notes", "Categories", E("Category", "Yellow"))]
    steps = [("subject only", [sj], None), ("body", [sj, Body("changed")], None), ("class only", [sj, Note("MessageClass", "IPM.StickyNote")], None)]
    return change_flow(side, "Notes", ver, base, steps)


def change_each(side, cls, ver, base, variants):
    """One item, one Change per variant (label, children); prints the item-level status of every Change and the final state."""
    out = []
    cid = side.ids(ver)[FOLDER[cls]]
    st = SUBJ_TAG[cls]
    key = side.reset(ver, cid)
    base_ad = [tag(*st, N("chgeach")) if x.name == ":".join(st) else x for x in base]
    r = side.req(ver, "Sync", sync_doc(key, cid, commands=[add_cmd(f"c{RUN}x{next(_CLIENT_IDS)}", _for_version(base_ad, ver))], deletes_as_moves="0", getchanges="0"))
    d = decode(r.content) if r.content else None
    sids = _collect(d, "ServerId") if d is not None else []
    side.created.setdefault((ver, cid), []).extend(sids)
    if not sids:
        return ["add failed " + (" ".join(render(d)) if d is not None else str(r.status_code))]
    key = d.find("Collections").find("Collection").get("SyncKey")
    for label, change in variants:
        ch = [tag(*st, N("chgeach")) if (x.name == ":".join(st) and x.text == "SAME") else x for x in change]
        r = side.req(ver, "Sync", sync_doc(key, cid, commands=[E("Change", E("ServerId", sids[0]), E("ApplicationData", *_for_version(ch, ver)))], deletes_as_moves="0", getchanges="0"))
        d = decode(r.content) if r.content else None
        if d is None:
            out.append(f"{label}: HTTP {r.status_code} empty")
            continue
        c = d.find("Collections").find("Collection") if d.find("Collections") is not None else None
        if c is None:
            out.append(f"{label}: " + " ".join(l.strip() for l in render(d)))
            continue
        key = c.get("SyncKey") or key
        resp = c.find("Responses")
        out.append(f"{label}: collection {c.get('Status')} change " + (resp.find("Change").get("Status") if resp is not None and resp.find("Change") is not None else "ok"))
    return out


EMPTY_CAL = ["Location", "Reminder", "Categories", "Recurrence", "Sensitivity", "BusyStatus", "AllDayEvent", "MeetingStatus", "Attendees", "Exceptions",
             "StartTime", "EndTime", "TimeZone", "Subject", "UID", "DtStamp", "OrganizerName", "OrganizerEmail", "ResponseRequested", "ResponseType"]
EMPTY_CON = ["FirstName", "LastName", "Email1Address", "MobilePhoneNumber", "Birthday", "Anniversary", "Picture", "Categories", "Children", "WebPage",
             "HomeAddressCity", "FileAs", "IMAddress", "NickName", "CustomerId", "Body"]
EMPTY_TASK = ["Importance", "Sensitivity", "Complete", "DateCompleted", "StartDate", "UtcStartDate", "DueDate", "UtcDueDate", "ReminderSet", "ReminderTime",
              "Categories", "Recurrence", "Subject", "Body"]


@scn("chg", "empty tag per element")
def _(side, ver):
    out = ["-- calendar"]
    cal = [("Calendar", t) for t in EMPTY_CAL]
    out += change_each(side, "Calendar", ver, chg_cal_base(), [(t, [Cal("Subject", "SAME"), Cal(t)]) for t in EMPTY_CAL])
    out.append("-- contacts")
    out += change_each(side, "Contacts", ver, chg_con_base(), [(t, [Con("FileAs", "SAME"), (tag("AirSyncBase", "Body") if t == "Body" else Con(t))]) for t in EMPTY_CON])
    out.append("-- tasks")
    out += change_each(side, "Tasks", ver, chg_task_base(), [(t, [Task("Subject", "SAME"), (tag("AirSyncBase", "Body") if t == "Body" else Task(t))]) for t in EMPTY_TASK])
    return out


# --------------------------------------------------------------------------------------------- runner

# --------------------------------------------------------------------------------------------- meetings (organizer)

def _inbox_of_attendee(side, token, wait=60):
    """What reatest2 received for the meeting `token`, read over EWS: class, subject, response flags."""
    import re
    t0 = time.time()
    while True:
        x = C._ews(side.ep, "reatest2@contoso.com", f'''<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape>
            <t:AdditionalProperties><t:FieldURI FieldURI="item:ItemClass"/><t:FieldURI FieldURI="calendar:IsResponseRequested"/></t:AdditionalProperties></m:ItemShape>
            <m:Restriction><t:Contains ContainmentMode="Substring" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="item:Subject"/>
            <t:Constant Value="{token}"/></t:Contains></m:Restriction><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>''')
        classes = re.findall(r"<t:ItemClass>([^<]*)</t:ItemClass>", x)
        if classes or time.time() - t0 > wait:
            y = C._ews(side.ep, side.ep.user, f'''<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape>
            <t:AdditionalProperties><t:FieldURI FieldURI="item:ItemClass"/></t:AdditionalProperties></m:ItemShape>
            <m:Restriction><t:Contains ContainmentMode="Substring" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="item:Subject"/>
            <t:Constant Value="{token}"/></t:Contains></m:Restriction><m:ParentFolderIds><t:DistinguishedFolderId Id="sentitems"/></m:ParentFolderIds></m:FindItem>''')
            return [f"attendee inbox: {sorted(classes)}", f"organizer sent items: {sorted(re.findall(r'<t:ItemClass>([^<]*)</t:ItemClass>', y))}"]
        time.sleep(3)


def _org_add(side, ver, name, attendees, extra=()):
    ad = base_appt(name) + [tag("Calendar", "Attendees", *[tag("Calendar", "Attendee", E("Email", e), E("Name", n), E("AttendeeType", "1")) for e, n in attendees])]
    ad = [x for x in ad if x.name != "Calendar:MeetingStatus"] + [Cal("MeetingStatus", "1"), *extra]
    out = create_and_read(side, "Calendar", ver, [(name, ad)])
    token = N(name)
    try:
        out += _inbox_of_attendee(side, token)
    finally:
        C._lab_cleanup(side.ep, token)
    return out


@scn("meet", "organizer add with attendee")
def _(side, ver):
    return _org_add(side, ver, "orgmeet", [("reatest2@contoso.com", "REA Test reatest2")])


@scn("meet", "organizer add with two attendees and an external one")
def _(side, ver):
    return _org_add(side, ver, "orgmeet2", [("reatest2@contoso.com", "REA Test reatest2"), ("nobody@example.invalid", "Outside")])


def _attendee_classes(side, token, expect, wait=45):
    import re
    t0 = time.time()
    while True:
        x = C._ews(side.ep, "reatest2@contoso.com", f'''<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>Default</t:BaseShape>
            <t:AdditionalProperties><t:FieldURI FieldURI="item:ItemClass"/></t:AdditionalProperties></m:ItemShape>
            <m:Restriction><t:Contains ContainmentMode="Substring" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="item:Subject"/>
            <t:Constant Value="{token}"/></t:Contains></m:Restriction><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>''')
        classes = sorted(re.findall(r"<t:ItemClass>([^<]*)</t:ItemClass>", x))
        if len(classes) >= expect or time.time() - t0 > wait:
            return classes
        time.sleep(3)


@scn("meet", "organizer change and delete of a sent meeting")
def _(side, ver):
    out = []
    cid = side.ids(ver)[FOLDER["Calendar"]]
    name = "orgchg"
    token = N(name)
    ad = base_appt(name) + [tag("Calendar", "Attendees", tag("Calendar", "Attendee", E("Email", "reatest2@contoso.com"), E("Name", "REA Test reatest2"), E("AttendeeType", "1")))]
    ad = [x for x in ad if x.name != "Calendar:MeetingStatus"] + [Cal("MeetingStatus", "1")]
    try:
        side.folders.pop(ver, None)
        cid = side.ids(ver)[FOLDER["Calendar"]]
        key = side.reset(ver, cid)
        r = side.req(ver, "Sync", sync_doc(key, cid, commands=[add_cmd(f"c{RUN}x{next(_CLIENT_IDS)}", _for_version(ad, ver))], deletes_as_moves="0", getchanges="0"))
        d = decode(r.content)
        sids = _collect(d, "ServerId")
        side.created.setdefault((ver, cid), []).extend(sids)
        key = d.find("Collections").find("Collection").get("SyncKey")
        out.append("add: " + " ".join(l.strip() for l in render(d) if l.strip().startswith("Status")))
        out.append(f"after add: {_attendee_classes(side, token, 1)}")
        change = [Cal("Subject", token + " v2")] if ver.startswith("16") else [x for x in ad if x.name != "Calendar:Subject"] + [Cal("Subject", token + " v2")]
        r = side.req(ver, "Sync", sync_doc(key, cid, commands=[E("Change", E("ServerId", sids[0]), E("ApplicationData", *_for_version(change, ver)))], deletes_as_moves="0", getchanges="0"))
        d = decode(r.content) if r.content else None
        out.append("change: " + (" ".join(l.strip() for l in render(d) if l.strip().startswith("Status")) if d is not None else f"empty {r.status_code}"))
        key = d.find("Collections").find("Collection").get("SyncKey") if d is not None and d.find("Collections") is not None else key
        out.append(f"after change: {_attendee_classes(side, token, 2)}")
        r = side.req(ver, "Sync", sync_doc(key, cid, commands=[E("Delete", E("ServerId", sids[0]))], deletes_as_moves="0", getchanges="0"))
        d = decode(r.content) if r.content else None
        out.append("delete: " + (" ".join(l.strip() for l in render(d) if l.strip().startswith("Status")) if d is not None else f"empty {r.status_code}"))
        out.append(f"after delete: {_attendee_classes(side, token, 3)}")
    finally:
        C._lab_cleanup(side.ep, token)
    return out


def run_side(ep, scenarios):
    side = Side(ep)
    res = {}
    ep.request("FolderSync", C.fs(), device=side.dev["14.1"])
    for cls in FOLDER:  # items left by earlier (aborted) runs
        side.created[("14.1", side.ids("14.1")[FOLDER[cls]])] = ["sweep"]
    cleanup(side)
    for group, name, fn in scenarios:
        for ver in ("14.1", "16.1"):
            try:
                res[(group, name, ver)] = "\n".join(fn(side, ver))
            except Exception as e:  # noqa: BLE001
                res[(group, name, ver)] = f"ERROR {type(e).__name__}: {str(e)[:200]}"
            try:
                cleanup(side)
            except Exception as e:  # noqa: BLE001
                print(f"cleanup {ep.label} {name} {ver}: {type(e).__name__}: {str(e)[:100]}", file=sys.stderr)
    return res


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--lab", default="https://192.0.2.104")
    ap.add_argument("--exmail", default="https://127.0.0.1:18443")
    ap.add_argument("--only", default="")
    ap.add_argument("--match", default="")
    ap.add_argument("--exmail-password", default=os.environ.get("EXMAIL_EAS_PASSWORD", "Secret-1"))
    ap.add_argument("--save", default="")
    ap.add_argument("--show-same", action="store_true")
    ap.add_argument("--cleanup-lab", action="store_true")
    ap.add_argument("--side", default="both", choices=["both", "lab", "exmail"])
    ap.add_argument("--spawn", default="", help="exmail binary to start privately (users reatest1/reatest2, password Secret-1); sets --exmail")
    ap.add_argument("--port", type=int, default=18943, help="https port of the private exmail of --spawn")
    a = ap.parse_args()
    proc = None
    if a.spawn:
        proc = spawn_exmail(os.path.abspath(a.spawn), a.port)
        a.exmail = f"https://127.0.0.1:{a.port}"
    try:
        return run_main(a)
    finally:
        if proc is not None:
            proc.kill()


def spawn_exmail(binary, port):
    import subprocess
    import tempfile
    tmp = tempfile.mkdtemp(prefix="exmail-easpim-")
    cfg = os.path.join(tmp, "exmail.toml")
    with open(cfg, "w", encoding="utf-8") as f:
        f.write(f'hostname = "texch.contoso.com"\ndomains = ["contoso.com"]\ndata_dir = "{tmp}/data"\n[listen]\nhttps = "127.0.0.1:{port}"\n')
    for u in C.ALLOWED:
        subprocess.run([binary, "-c", cfg, "user", "add", u, "--name", "REA Test " + u.split("@")[0]], input=b"Secret-1\n", check=True, stdout=subprocess.DEVNULL)
    proc = subprocess.Popen([binary, "-c", cfg, "serve"], stdout=open(os.path.join(tmp, "log"), "w"), stderr=subprocess.STDOUT)
    import requests
    for _ in range(100):
        try:
            requests.get(f"https://127.0.0.1:{port}/healthcheck", verify=False, timeout=1)
            return proc
        except requests.RequestException:
            time.sleep(0.1)
    proc.kill()
    sys.exit("exmail did not start; see " + tmp)


def run_main(a):
    scen = [s for s in SCENARIOS if (not a.only or s[0] in a.only.split(",")) and a.match in s[1]]
    user = "reatest1@contoso.com"
    lab = C.Endpoint("lab", a.lab, user, C.lab_password(user))
    mine = C.Endpoint("exmail", a.exmail, user, a.exmail_password)
    lab.other_password = C.lab_password("reatest2@contoso.com")
    mine.other_password = a.exmail_password
    import concurrent.futures as cf
    with cf.ThreadPoolExecutor(max_workers=2) as pool:
        fl = pool.submit(run_side, lab, scen) if a.side in ("both", "lab") else None
        fm = pool.submit(run_side, mine, scen) if a.side in ("both", "exmail") else None
        lres = fl.result() if fl else {}
        mres = fm.result() if fm else {}
    if a.cleanup_lab:
        C.cleanup_lab()
    diffs = 0
    saved = []
    for group, name, _ in scen:
        for ver in ("14.1", "16.1"):
            k = (group, name, ver)
            l, m = lres.get(k, ""), mres.get(k, "")
            if l.startswith("ERROR") or m.startswith("ERROR") or "ERROR" in l.split("\n")[0]:
                print(f"ERROR [{group}] {name} {ver}: lab={l[:150]!r} exmail={m[:150]!r}")
                diffs += 1
                continue
            saved.append(f"##### [{group}] {name} {ver}\n--- lab\n{l}\n--- exmail\n{m}\n")
            if l == m:
                if a.show_same:
                    print(f"SAME  [{group}] {name} {ver}")
                continue
            diffs += 1
            print(f"DIFF  [{group}] {name} {ver}")
            for line in difflib.unified_diff(l.split("\n"), m.split("\n"), "lab", "exmail", lineterm="", n=1):
                print("   " + line)
    if a.save:
        with open(a.save, "w", encoding="utf-8") as f:
            f.write("\n".join(saved))
    print(f"{len(scen) * 2} comparisons, {diffs} different")
    return 1 if diffs else 0


if __name__ == "__main__":
    sys.exit(main())
