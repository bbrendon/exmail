#!/usr/bin/env python3
"""Lab/exmail ActiveSync comparison, second half of eas_compare_pim.py: ItemOperations Fetch and Find/Search of
Calendar, Contacts, Tasks and Notes items, and every Settings Get.  The fixtures (recurring meeting with an
exception, contact with all common fields and a photo, task with a due date and recurrence, a note) are created
through Sync Add on both servers (every name starts with PIM<run>), fetched/searched with the same requests, and
deleted again at the end of each scenario.  Uses the harness of eas_compare_pim.py (same options, same --spawn).
Only the lab test account reatest1 is used.

    tests/e2e/.venv/bin/python tests/live/eas_compare_pimops.py --spawn target/debug/exmail [--match text] [--save out.txt]
"""
import base64
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import eas_compare_pim as P  # noqa: E402
from eas_compare_pim import (E, Cal, Con, Task, Note, Body, N, RUN, FOLDER, add_cmd, decode, render, rec,  # noqa: E402
                             sync_doc, tag, _CLIENT_IDS, _for_version, base_appt)

scn = P.scn
PNG = base64.b64encode(bytes.fromhex("89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c6360000002000001e221bc330000000049454e44ae426082")).decode()


def fixtures(cls, ver):
    """name -> ApplicationData of the rich items of the class."""
    if cls == "Calendar":
        ad = base_appt("rec meeting")
        ad.append(rec(0, Interval=1, Occurrences=6))
        ad.append(Body("meeting body"))
        if ver == "14.1":  # the lab answers Status 6 to Exceptions in an Add at 16.x
            ad.append(tag("Calendar", "Exceptions",
                          Cal("Exception", Cal("Deleted", "1"), Cal("ExceptionStartTime", "20261216T150000Z")),
                          Cal("Exception", Cal("Deleted", "0"), Cal("ExceptionStartTime", "20261217T150000Z"), Cal("StartTime", "20261217T170000Z"),
                              Cal("EndTime", "20261217T180000Z"), Cal("Subject", N("rec exc")), Cal("Location", "Elsewhere"), Cal("Reminder", "30"))))
        return [("rec meeting", ad), ("plain", base_appt("plain"))]
    if cls == "Contacts":
        return [("full", [Con("FileAs", N("full")), Con("FirstName", "Anna"), Con("MiddleName", "B"), Con("LastName", N("full")), Con("Title", "Dr"),
                          Con("Email1Address", "anna@example.com"), Con("MobilePhoneNumber", "+1 555 0100"), Con("BusinessPhoneNumber", "555 0103"),
                          Con("CompanyName", "Contoso"), Con("Department", "R&D"), Con("JobTitle", "Engineer"),
                          Con("HomeAddressStreet", "1 Home St"), Con("HomeAddressCity", "Town"), Con("BusinessAddressStreet", "2 Work St"),
                          Con("WebPage", "http://example.com"), Con("IMAddress", "anna@im"), Con("Picture", PNG),
                          tag("Contacts", "Categories", E("Category", "Red")), Con("Birthday", "1980-01-02T00:00:00.000Z"), Body("contact notes")])]
    if cls == "Tasks":
        return [("recur due", [Task("Subject", N("recur due")), Task("StartDate", "2026-12-10T00:00:00.000Z"), Task("UtcStartDate", "2026-12-10T08:00:00.000Z"),
                               Task("DueDate", "2026-12-15T00:00:00.000Z"), Task("UtcDueDate", "2026-12-15T08:00:00.000Z"), Task("Importance", "2"),
                               Task("ReminderSet", "1"), Task("ReminderTime", "2026-12-15T06:00:00.000Z"),
                               tag("Tasks", "Recurrence", Task("Start", "2026-12-10T08:00:00.000Z"), Task("Type", "1"), Task("Interval", "1"),
                                   Task("DayOfWeek", "2"), Task("Regenerate", "0"), Task("DeadOccur", "0"), Task("Occurrences", "5")),
                               Body("task body")])]
    return [("note", [Note("Subject", N("note")), Note("MessageClass", "IPM.StickyNote"), Body("note text\r\nline 2"),
                      tag("Notes", "Categories", E("Category", "Yellow"))])]


def create(side, cls, ver):
    """Adds the fixtures; returns (collection id, {name: server id})."""
    cid = side.ids(ver)[FOLDER[cls]]
    key = side.reset(ver, cid)
    fx = fixtures(cls, ver)
    cids = {f"c{RUN}y{next(_CLIENT_IDS)}": n for n, _ in fx}
    cmds = [add_cmd(c, _for_version(ad, ver)) for c, (n, ad) in zip(cids, fx)]
    r = side.req(ver, "Sync", sync_doc(key, cid, commands=cmds, deletes_as_moves="0", getchanges="0"))
    d = decode(r.content)
    sids = {}
    resp = d.find("Collections").find("Collection").find("Responses")
    for a in resp.find_all("Add") if resp is not None else []:
        sids[cids[a.get("ClientId")]] = a.get("ServerId")
    side.created.setdefault((ver, cid), []).extend(sids.values())
    return cid, sids


def fetch_cases(cid, sid):
    def FE(*c):
        return E("Fetch", E("Store", "Mailbox"), E("AirSync:CollectionId", cid), E("AirSync:ServerId", sid), *c)

    def BP(t, *x):
        return E("AirSyncBase:BodyPreference", E("Type", t), *x)
    return [
        ("plain", [FE()]),
        ("bodypref text", [FE(E("Options", BP("1")))]),
        ("bodypref html", [FE(E("Options", BP("2")))]),
        ("bodypref text trunc 5", [FE(E("Options", BP("1", E("TruncationSize", "5"))))]),
        ("bodypref mime", [FE(E("Options", BP("4")))]),
        ("bodypref all", [FE(E("Options", BP("1"), BP("2"), BP("4")))]),
        ("range option", [FE(E("Options", E("Range", "0-3")))]),
        ("missing id", [E("Fetch", E("Store", "Mailbox"), E("AirSync:CollectionId", cid), E("AirSync:ServerId", cid + ":99999"))]),
        ("fetch twice", [FE(), FE()]),
    ]


def render_resp(r):
    if not r.content:
        return [f"HTTP {r.status_code} empty"]
    return render(decode(r.content))


@scn("ops", "itemoperations fetch of pim items")
def _(side, ver):
    out = []
    for cls in ("Calendar", "Contacts", "Tasks", "Notes"):
        cid, sids = create(side, cls, ver)
        for name, sid in sorted(sids.items()):
            for label, cmds in fetch_cases(cid, sid):
                out.append(f"== {cls} {name}: {label}")
                out.extend(render_resp(side.req(ver, "ItemOperations", E("ItemOperations:ItemOperations", *cmds))))
    return out


def find_cases(cid, cls, word):
    def F(*opts, q=word):
        return E("Find:Find", E("SearchId", "S1"), E("ExecuteSearch", E("MailBoxSearchCriterion",
                 E("Query", E("AirSync:Class", cls), E("AirSync:CollectionId", cid), E("FreeText", q)), *opts)))
    return [("range", F(E("Options", E("Range", "0-9")))), ("no options", F()),
            ("no match", F(E("Options", E("Range", "0-9")), q="qqxxyy" + RUN)),
            ("bodypref", F(E("Options", E("Range", "0-9"), E("AirSyncBase:BodyPreference", E("Type", "1")))))]


def sid_shape(sid):
    # The lab's 16.1 ServerId is the 60 character UrlTokenEncode of two long-term ids, below 16.1 `<collection>:<n>`.
    return "token(60)" if len(sid) == 60 and ":" not in sid else ("text(c:n)" if ":" in sid else "other(%d)" % len(sid))


@scn("ops", "server ids of 16.1 are self-contained")
def _(side, ver):
    """ServerId shape, and Fetch / MeetingResponse of an item with the right, an unknown and another CollectionId."""
    out = []
    cid, sids = create(side, "Calendar", ver)
    other = side.ids(ver)["Contacts"]
    sid = sids["plain"]
    out.append(f"== shape {sid_shape(sid)}")
    for label, c in (("own", cid), ("unknown", "99999"), ("other", other)):
        body = E("ItemOperations:ItemOperations", E("Fetch", E("Store", "Mailbox"), E("AirSync:CollectionId", c), E("AirSync:ServerId", sid),
                                                    E("Options", E("AirSyncBase:BodyPreference", E("Type", "1")))))
        r = decode(side.req(ver, "ItemOperations", body).content)
        fe = r.find("Response").find("Fetch")
        out.append(f"== fetch {label}: status {fe.get('Status')}")
    for label, c in (("own", cid), ("unknown", "99999")):
        body = E("MeetingResponse:MeetingResponse", E("Request", E("UserResponse", "1"), E("CollectionId", c), E("RequestId", sid)))
        r = decode(side.req(ver, "MeetingResponse", body).content)
        res = r.find("Result")
        out.append(f"== meetingresponse {label}: status {res.get('Status') if res is not None else r.get('Status')}")
    return out


@scn("ops", "find and search in pim folders")
def _(side, ver):
    out = []
    for cls in ("Calendar", "Contacts", "Tasks", "Notes"):
        cid, sids = create(side, cls, ver)
        word = f"PIM{RUN}"
        for label, body in find_cases(cid, cls, word):
            out.append(f"== Find {cls}: {label}")
            out.extend(render_resp(side.req(ver, "Find", body)))
        if ver == "14.1":
            for q in (word, "qqxxyy" + RUN):
                out.append(f"== Search Mailbox {cls}: {q[:3]}")
                body = E("Search:Search", E("Search:Store", E("Name", "Mailbox"),
                         E("Query", E("And", E("AirSync:Class", cls), E("AirSync:CollectionId", cid), E("FreeText", q))),
                         E("Options", E("Range", "0-9"))))
                out.extend(render_resp(side.req(ver, "Search", body)))
    return out


def exc_item(name, master_body=None, busy=None, exc_body=None, reminder="30", location=True, deleted=False):
    ad = base_appt(name)
    ad.append(rec(0, Interval=1, Occurrences=6))
    if master_body:
        ad.append(Body(master_body))
    kids = [Cal("Deleted", "0"), Cal("ExceptionStartTime", "20261217T150000Z"), Cal("StartTime", "20261217T170000Z"), Cal("EndTime", "20261217T180000Z"),
            Cal("Subject", N(name + " exc"))]
    if location:
        kids.append(Cal("Location", "Elsewhere"))
    if reminder:
        kids.append(Cal("Reminder", reminder))
    if busy:
        kids.append(Cal("BusyStatus", busy))
    if exc_body:
        kids.append(Body(exc_body))
    exc = [Cal("Exception", *kids)]
    if deleted:
        exc.insert(0, Cal("Exception", Cal("Deleted", "1"), Cal("ExceptionStartTime", "20261216T150000Z")))
    ad.append(tag("Calendar", "Exceptions", *exc))
    return (name, ad)


@scn("ops", "calendar exception variants")
def _(side, ver):
    if ver != "14.1":
        return ["(exceptions are created through 14.1: the lab answers Status 6 to Exceptions in an Add at 16.x)"]
    fx = [exc_item("e1 plain"), exc_item("e2 master body", master_body="master text"), exc_item("e3 busy", busy="1"),
          exc_item("e4 own body", exc_body="exception text"), exc_item("e5 both bodies", master_body="master text", exc_body="exception text"),
          exc_item("e6 busy same", busy="2"), exc_item("e7 no reminder", reminder=None, location=False),
          exc_item("e8 deleted", deleted=True), exc_item("e9 deleted body", master_body="master text", deleted=True), exc_item("ea deleted busy", busy="1", deleted=True)]
    return P.create_and_read(side, "Calendar", ver, fx, opts=E("Options", tag("AirSyncBase", "BodyPreference", E("Type", "1"))), also_read=("16.1",))


@scn("ops", "settings get")
def _(side, ver):
    def ST(*c):
        return E("Settings:Settings", *c)
    cases = [("userinfo get", ST(E("UserInformation", E("Get")))), ("oof get html", ST(E("Oof", E("Get", E("BodyType", "HTML"))))),
             ("oof get text", ST(E("Oof", E("Get", E("BodyType", "Text"))))), ("devpass get", ST(E("DevicePassword", E("Get")))),
             ("devinfo get", ST(E("DeviceInformation", E("Get")))), ("rights get", ST(E("RightsManagementInformation", E("Get")))),
             ("all gets", ST(E("RightsManagementInformation", E("Get")), E("UserInformation", E("Get")), E("Oof", E("Get", E("BodyType", "Text"))))),
             ("tzoffsets", ST(E("TimeZoneOffsets", E("Get", E("StartTime", "2027-01-01T00:00:00.000Z"), E("EndTime", "2027-12-31T00:00:00.000Z"))))),
             ("tzoffsets bad start", ST(E("TimeZoneOffsets", E("Get", E("StartTime", "2027-01-01"), E("EndTime", "2027-12-31T00:00:00.000Z"))))),
             ("tzoffsets reversed", ST(E("TimeZoneOffsets", E("Get", E("StartTime", "2027-12-31T00:00:00.000Z"), E("EndTime", "2027-01-01T00:00:00.000Z"))))),
             ("rules", ST(E("Rules", E("Get"))))]
    out = []
    if side.ep.label == "exmail":
        # The lab test account has an Oof setting (disabled, with a window and "in" / "out" HTML messages); the same data here.
        def msg(who, text):
            return E("OofMessage", E(who), E("Enabled", "1"), E("ReplyMessage", text), E("BodyType", "HTML"))
        side.req(ver, "Settings", ST(E("Oof", E("Set", E("OofState", "0"), E("StartTime", "2026-12-12T15:00:00.000Z"), E("EndTime", "2026-12-13T15:00:00.000Z"),
                                           msg("AppliesToInternal", "in"), msg("AppliesToExternalKnown", "out"), msg("AppliesToExternalUnknown", "out")))))
    for label, body in cases:
        out.append(f"== Settings {label}")
        out.extend(render_resp(side.req(ver, "Settings", body)))
    return out


@scn("ops", "settings oof set")
def _(side, ver):
    """Settings Oof Set (OofSetting.ProcessSet): TEXT to HTML, the conflict and validation statuses; every case is followed
    by an Oof Get (HTML).  The lab account's own setting (disabled, window, "in" / "out") is put back at the end."""
    def ST(*c):
        return E("Settings:Settings", *c)

    def m(who, enabled="1", text="hello", bt="HTML"):
        kids = [E(who), E("Enabled", enabled)]
        if text is not None:
            kids.append(E("ReplyMessage", text))
        if bt is not None:
            kids.append(E("BodyType", bt))
        return E("OofMessage", *kids)

    I, K, U = "AppliesToInternal", "AppliesToExternalKnown", "AppliesToExternalUnknown"
    win = (E("StartTime", "2026-12-12T15:00:00.000Z"), E("EndTime", "2026-12-13T15:00:00.000Z"))
    fut = (E("StartTime", "2027-03-01T10:00:00.000Z"), E("EndTime", "2027-03-02T10:00:00.000Z"))
    past = (E("StartTime", "2020-03-01T10:00:00.000Z"), E("EndTime", "2020-03-02T10:00:00.000Z"))
    both = lambda who, text: E("OofMessage", E(who[0]), E(who[1]), E("Enabled", "1"), E("ReplyMessage", text), E("BodyType", "HTML"))
    cases = [
        ("text bodies", E("OofState", "0"), *win, m(I, text="in <b>& out\r\nline 2\r\n\r\nhttp://x.example/a b", bt="TEXT"), m(K, text="k <\u00e9>\n\n  indented", bt="text"), m(U, text="k <\u00e9>\n\n  indented", bt="Text")),
        ("text empty lines", E("OofState", "0"), m(I, text="\r\n\r\nx\r\n", bt="TEXT")),
        ("html bodies", E("OofState", "1"), m(I, text="<p>in</p>"), m(K, text="<p>out</p>"), m(U, text="<p>out</p>")),
        ("internal twice", E("OofState", "0"), m(I, text="a"), m(I, text="b")),
        ("known twice", E("OofState", "0"), m(K, text="a"), m(K, text="b")),
        ("known+unknown one message", E("OofState", "0"), both((K, U), "kuu")),
        ("known+unknown one message disabled", E("OofState", "0"), E("OofMessage", E(K), E(U), E("Enabled", "0"))),
        ("known and unknown differ", E("OofState", "0"), m(K, text="kk"), m(U, text="uu")),
        ("known and unknown equal", E("OofState", "0"), m(K, text="same"), m(U, text="same")),
        ("unknown then known differ", E("OofState", "0"), m(U, text="uu"), m(K, text="kk")),
        ("unknown on, known off", E("OofState", "0"), m(U, text="uu"), m(K, enabled="0", text="kk")),
        ("known on, unknown off", E("OofState", "0"), m(K, text="kk"), m(U, enabled="0", text="uu")),
        ("known off, unknown on", E("OofState", "0"), m(K, enabled="0", text="kk"), m(U, text="uu")),
        ("all disabled", E("OofState", "0"), m(I, enabled="0", text="a"), m(K, enabled="0", text="b"), m(U, enabled="0", text="c")),
        ("combined then known twice", E("OofState", "0"), both((K, U), "kuu"), m(K, text="kk")),
        ("scheduled future", E("OofState", "2"), *fut, m(I, text="sched")),
        ("scheduled past", E("OofState", "2"), *past, m(I, text="sched")),
        ("scheduled no window", E("OofState", "2"), m(I, text="sched2")),
        ("start only", E("OofState", "0"), E("StartTime", "2027-03-01T10:00:00.000Z"), m(I, text="so")),
        ("end only", E("OofState", "0"), E("EndTime", "2027-03-02T10:00:00.000Z"), m(I, text="eo")),
        ("reversed window disabled", E("OofState", "0"), E("StartTime", "2027-03-02T10:00:00.000Z"), E("EndTime", "2027-03-01T10:00:00.000Z"), m(I, text="rw")),
        ("reversed window state only", E("OofState", "1"), E("StartTime", "2027-03-02T10:00:00.000Z"), E("EndTime", "2027-03-01T10:00:00.000Z")),
        ("reversed window scheduled", E("OofState", "2"), E("StartTime", "2027-03-02T10:00:00.000Z"), E("EndTime", "2027-03-01T10:00:00.000Z")),
        ("equal window disabled", E("OofState", "0"), E("StartTime", "2027-03-01T10:00:00.000Z"), E("EndTime", "2027-03-01T10:00:00.000Z"), m(I, text="ew")),
        ("window disabled", E("OofState", "0"), E("StartTime", "2027-03-01T10:00:00.000Z"), E("EndTime", "2027-03-02T10:00:00.000Z"), m(I, text="wd")),
        ("bad time format", E("OofState", "0"), E("StartTime", "2027-03-01T10:00:00Z"), E("EndTime", "2027-03-02T10:00:00.000Z")),
        ("bad state", E("OofState", "3"), m(I, text="bs")),
        ("bad body type", E("OofState", "0"), m(I, text="bt", bt="RTF")),
        ("no body type", E("OofState", "0"), m(I, text="nb", bt=None)),
        ("no reply message", E("OofState", "0"), m(I, text=None, bt=None)),
        ("no reply message but body type", E("OofState", "0"), m(I, text=None)),
        ("empty reply", E("OofState", "0"), m(I, text="")),
        ("message without audience", E("OofState", "0"), E("OofMessage", E("Enabled", "1"), E("ReplyMessage", "x"), E("BodyType", "HTML"))),
        ("state only", E("OofState", "1")),
        ("state only disabled", E("OofState", "0")),
        ("failed set changes nothing", E("OofState", "1"), m(I, text="zzz-not-saved"), m(I, text="dup")),
    ]
    out = []
    side.req(ver, "Settings", ST(E("Oof", E("Set", E("OofState", "0"), *win, m(I, text="in"), m(K, text="out"), m(U, text="out")))))
    for label, *kids in cases:
        out.append(f"== Settings Oof Set {label}")
        out.extend(render_resp(side.req(ver, "Settings", ST(E("Oof", E("Set", *kids))))))
        out.extend(render_resp(side.req(ver, "Settings", ST(E("Oof", E("Get", E("BodyType", "HTML")))))))
    out.append("== Settings Oof restore")
    out.extend(render_resp(side.req(ver, "Settings", ST(E("Oof", E("Set", E("OofState", "0"), *win, m(I, text="in"), m(K, text="out"), m(U, text="out")))))))
    return out


if __name__ == "__main__":
    sys.exit(P.main())
