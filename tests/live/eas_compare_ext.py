#!/usr/bin/env python3
"""Second batch of lab/exmail ActiveSync comparisons (see eas_compare.py): the commands iOS Mail and Outlook for
iOS use besides Sync and Ping.  Search (GAL and Mailbox), ResolveRecipients, GetItemEstimate, ItemOperations,
Settings, Provision, ValidateCert, Find, MoveItems.  Needs one message with an attachment in the Inbox of
reatest1 on both servers; it is sent by the first scenario that needs it and removed again at the end (lab, EWS).

    tests/e2e/.venv/bin/python tests/live/eas_compare_ext.py [--match text] [--show-same] ...   (same options as eas_compare.py)
"""
import os
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import eas_compare as C  # noqa: E402
from eas_compare import E, decode, folder_ids, scenario, sync_body  # noqa: E402
import re  # noqa: E402

C.MASK.add("FileReference")
_orig_view = C.view


def view(r, strip=(), keep=()):
    """The comparison view without FirstName/LastName (the lab directory has them, exmail accounts do not)."""
    t = re.sub(r"<(FirstName|LastName)>[^<]*</\1>", "", _orig_view(r, strip, keep))
    return re.sub(r"<(DateReceived|EstimatedDataSize)>[^<]*</\1>", "", t)

TOKEN = "cmpext" + C.RUN
WORD = "zebrafish" + C.RUN
_fix = {}
_lock = threading.Lock()


def fixture(ep):
    """Sends a message with an attachment from reatest1 to itself and returns (inbox id, server id, file reference, long id)."""
    with _lock:
        if ep.label in _fix:
            return _fix[ep.label]
        dev = f"{C.DEVICE_PREFIX}{C.RUN}FX"
        mime = (f"From: reatest1@contoso.com\r\nTo: reatest1@contoso.com\r\nSubject: {TOKEN} {WORD}\r\nMIME-Version: 1.0\r\n"
                "Content-Type: multipart/mixed; boundary=BND\r\n\r\n--BND\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n"
                f"hello {WORD} body text for the search\r\n--BND\r\nContent-Type: text/plain; name=\"a.txt\"\r\n"
                "Content-Disposition: attachment; filename=\"a.txt\"\r\n\r\nattachment content\r\n--BND--\r\n").encode()
        r = ep.request("SendMail", E("ComposeMail:SendMail", E("ClientId", "x" + C.RUN), E("SaveInSentItems"), E("Mime", mime)), device=dev)
        assert r.status_code == 200 and not r.content, r.status_code
        ids = folder_ids(ep, dev)
        adds = [a for a in C._folder_adds(ep, dev, ids["Inbox"], TOKEN, "14.1", wait=90) if a.find("ApplicationData").get("Subject", "").startswith(TOKEN)]
        assert adds, "fixture message did not arrive"
        ad = adds[0].find("ApplicationData")
        att = ad.find("Attachments")
        ref = None
        if att is not None:
            a = att.find("Attachment")
            ref = a.get("FileReference") if a is not None else None
        # Long id from a Search
        q = E("Search:Search", E("Store", E("Name", "Mailbox"), E("Query", E("And", E("AirSync:Class", "Email"), E("AirSync:CollectionId", ids["Inbox"]), E("FreeText", WORD))),
                                 E("Options", E("Range", "0-9"))))
        sr = ep.request("Search", q, device=dev)
        long_id = None
        if sr.content:
            res = decode(sr.content).find("Response")
            st = res.find("Store") if res is not None else None
            rs = st.find("Result") if st is not None else None
            long_id = rs.get("LongId") if rs is not None else None
        _fix[ep.label] = (ids["Inbox"], adds[0].get("ServerId"), ref, long_id, dev)
        return _fix[ep.label]


def cleanup_fixture(ep):
    if ep.label == "lab":
        C._lab_cleanup(ep, TOKEN)


def lines(out):
    return "\n      ".join(out)


KEEP = ("Range", "Total", "EmailAddress", "Alias", "Status", "Class", "Subject", "Type", "Estimate")


def S(name, q, *opts):
    return E("Search:Search", E("Store", E("Name", name), E("Query", q), E("Options", *opts)))


def mailq(cid, text, cls="Email"):
    return E("And", E("AirSync:Class", cls), E("AirSync:CollectionId", cid), E("FreeText", text))


@scenario("ext", "search gal options")
def _(ep, device):
    out = []
    for ver in ("14.1", "16.1"):
        for label, opts in [("picture", [E("Range", "0-9"), E("Picture", E("MaxSize", "100"), E("MaxPictures", "2"))]),
                            ("picture zero", [E("Range", "0-9"), E("Picture", E("MaxSize", "0"), E("MaxPictures", "0"))]),
                            ("range 1-1", [E("Range", "1-1")]), ("range 5-2", [E("Range", "5-2")]), ("range 0-999", [E("Range", "0-999")]),
                            ("range -1-3", [E("Range", "-1-3")]),
                            ("no options", None), ("wrong first", [E("RebuildResults"), E("Range", "0-9")]),
                            ("deeptraversal", [E("DeepTraversal"), E("Range", "0-9")]),
                            ("picture only", [E("Picture", E("MaxSize", "100"))])]:
            q = E("Search:Search", E("Store", E("Name", "GAL"), E("Query", "reatest"), *([E("Options", *opts)] if opts is not None else [])))
            out.append(f"{ver} {label}: " + view(ep.request("Search", q, device=device, ver=ver), keep=KEEP))
        out.append(f"{ver} mixed case store: " + view(ep.request("Search", S("gal", "reatest", E("Range", "0-9")), device=device, ver=ver), keep=KEEP))
        out.append(f"{ver} two stores: " + view(ep.request("Search", E("Search:Search", E("Store", E("Name", "GAL"), E("Query", "reatest")), E("Store", E("Name", "GAL"), E("Query", "reatest"))), device=device, ver=ver), keep=KEEP))
        out.append(f"{ver} by alias: " + view(ep.request("Search", S("GAL", "reatest2", E("Range", "0-9")), device=device, ver=ver), keep=KEEP))
        out.append(f"{ver} by address: " + view(ep.request("Search", S("GAL", "reatest1@contoso.com", E("Range", "0-9")), device=device, ver=ver), keep=KEEP))
        out.append(f"{ver} query too long: " + view(ep.request("Search", S("GAL", "a" * 300, E("Range", "0-9")), device=device, ver=ver), keep=KEEP))
        out.append(f"{ver} query 1 char: " + view(ep.request("Search", S("GAL", "r", E("Range", "0-9")), device=device, ver=ver), keep=KEEP))
        out.append(f"{ver} query wildcard: " + view(ep.request("Search", S("GAL", "rea*", E("Range", "0-9")), device=device, ver=ver), keep=KEEP))
    return lines(out)


@scenario("ext", "search mailbox")
def _(ep, device):
    inbox, sid, ref, lid, device = fixture(ep)
    out = []
    for ver in ("14.1", "16.1"):
        for label, q, opts in [
            ("freetext", mailq(inbox, WORD), [E("Range", "0-9")]),
            ("freetext, class absent", E("And", E("AirSync:CollectionId", inbox), E("FreeText", WORD)), [E("Range", "0-9")]),
            ("freetext, collection absent", E("And", E("AirSync:Class", "Email"), E("FreeText", WORD)), [E("Range", "0-9")]),
            ("deeptraversal", mailq(inbox, WORD), [E("Range", "0-9"), E("DeepTraversal")]),
            ("rebuild", mailq(inbox, WORD), [E("Range", "0-9"), E("RebuildResults")]),
            ("no range", mailq(inbox, WORD), []),
            ("range 0-0", mailq(inbox, WORD), [E("Range", "0-0")]),
            ("range 1-5 (past the end)", mailq(inbox, WORD), [E("Range", "1-5")]),
            ("no match", mailq(inbox, "qqxxyy" + C.RUN), [E("Range", "0-9")]),
            ("bodypref", mailq(inbox, WORD), [E("Range", "0-9"), E("AirSyncBase:BodyPreference", E("Type", "1"), E("TruncationSize", "20"))]),
            ("bodypref html", mailq(inbox, WORD), [E("Range", "0-9"), E("AirSyncBase:BodyPreference", E("Type", "2"), E("AllOrNone", "1"), E("Preview", "50"))]),
            ("mimesupport", mailq(inbox, WORD), [E("Range", "0-9"), E("MIMESupport", "2")]),
            ("rightsmgmt", mailq(inbox, WORD), [E("Range", "0-9"), E("RightsManagementSupport", "1")]),
            ("class Calendar", mailq(inbox, WORD, "Calendar"), [E("Range", "0-9")]),
            ("class Bogus", mailq(inbox, WORD, "Bogus"), [E("Range", "0-9")]),
            ("collection unknown", mailq("999999", WORD), [E("Range", "0-9")]),
            ("collection non-numeric", mailq("abc", WORD), [E("Range", "0-9")]),
            ("empty freetext", mailq(inbox, ""), [E("Range", "0-9")]),
            ("freetext only", E("FreeText", WORD), [E("Range", "0-9")]),
            ("greater than date", E("And", E("AirSync:Class", "Email"), E("AirSync:CollectionId", inbox), E("GreaterThan", E("Email:DateReceived"), E("Value", "2000-01-01T00:00:00.000Z"))), [E("Range", "0-0")]),
            ("less than date", E("And", E("AirSync:Class", "Email"), E("AirSync:CollectionId", inbox), E("LessThan", E("Email:DateReceived"), E("Value", "2000-01-01T00:00:00.000Z"))), [E("Range", "0-0")]),
            ("equalto subject", E("And", E("AirSync:Class", "Email"), E("AirSync:CollectionId", inbox), E("EqualTo", E("Email:Subject"), E("Value", TOKEN + " " + WORD))), [E("Range", "0-0")]),
            ("two collections", E("And", E("AirSync:Class", "Email"), E("AirSync:CollectionId", inbox), E("AirSync:CollectionId", inbox), E("FreeText", WORD)), [E("Range", "0-0")]),
            ("with ConversationId", E("And", E("AirSync:Class", "Email"), E("AirSync:CollectionId", inbox), E("FreeText", WORD)), [E("Range", "0-0"), E("ConversationId")]),
        ]:
            out.append(f"{ver} {label}: " + view(ep.request("Search", S("Mailbox", q, *opts), device=device, ver=ver), keep=KEEP))
        out.append(f"{ver} DocumentLibrary: " + view(ep.request("Search", S("DocumentLibrary", E("And", E("Class", "Documents")), E("Range", "0-9")), device=device, ver=ver), keep=KEEP))
        out.append(f"{ver} store name empty: " + view(ep.request("Search", S("", WORD, E("Range", "0-9")), device=device, ver=ver), keep=KEEP))
        out.append(f"{ver} no query: " + view(ep.request("Search", E("Search:Search", E("Store", E("Name", "Mailbox"), E("Options", E("Range", "0-9")))), device=device, ver=ver), keep=KEEP))
        out.append(f"{ver} no store: " + view(ep.request("Search", E("Search:Search"), device=device, ver=ver), keep=KEEP))
    return lines(out)


@scenario("ext", "search mailbox result shape")
def _(ep, device):
    inbox, sid, ref, lid, device = fixture(ep)
    r = ep.request("Search", S("Mailbox", mailq(inbox, WORD), E("Range", "0-9"), E("AirSyncBase:BodyPreference", E("Type", "1"))), device=device, ver="14.1")
    return "full: " + C.norm_doc(decode(r.content)).replace(WORD, "W").replace(TOKEN, "T")


@scenario("ext", "resolverecipients options")
def _(ep, device):
    out = []
    RO = lambda *c: E("ResolveRecipients:Options", *c)  # noqa: E731
    RR = lambda to, *o: E("ResolveRecipients:ResolveRecipients", *[E("To", t) for t in to], *o)  # noqa: E731
    keep = ("EmailAddress", "Status", "Type", "RecipientCount", "CertificateCount", "MergedFreeBusy")
    tm = "2027-12-01T08:00:00.000Z"
    te = "2027-12-02T08:00:00.000Z"
    for ver in ("14.1", "16.1"):
        cases = [
            ("certificates 1", RR(["reatest2@contoso.com"], RO(E("CertificateRetrieval", "1")))),
            ("certificates 2 max", RR(["reatest2@contoso.com"], RO(E("CertificateRetrieval", "2"), E("MaxCertificates", "3")))),
            ("certificates 3", RR(["reatest2@contoso.com"], RO(E("CertificateRetrieval", "3"), E("MaxCertificates", "2")))),
            ("certificates 4", RR(["reatest2@contoso.com"], RO(E("CertificateRetrieval", "4")))),
            ("certificates bad max", RR(["reatest2@contoso.com"], RO(E("CertificateRetrieval", "2"), E("MaxCertificates", "99999")))),
            ("certificates max 0", RR(["reatest2@contoso.com"], RO(E("CertificateRetrieval", "2"), E("MaxCertificates", "0")))),
            ("max ambiguous", RR(["reatest"], RO(E("MaxAmbiguousRecipients", "1")))),
            ("max ambiguous 0", RR(["reatest"], RO(E("MaxAmbiguousRecipients", "0")))),
            ("max ambiguous 9999", RR(["reatest"], RO(E("MaxAmbiguousRecipients", "9999")))),
            ("ambiguous no options", RR(["reatest"])),
            ("availability", RR(["reatest2@contoso.com"], RO(E("Availability", E("StartTime", tm), E("EndTime", te))))),
            ("availability self", RR(["reatest1@contoso.com"], RO(E("Availability", E("StartTime", tm), E("EndTime", te))))),
            ("availability no end", RR(["reatest2@contoso.com"], RO(E("Availability", E("StartTime", tm))))),
            ("availability reversed", RR(["reatest2@contoso.com"], RO(E("Availability", E("StartTime", te), E("EndTime", tm))))),
            ("availability too long", RR(["reatest2@contoso.com"], RO(E("Availability", E("StartTime", "2027-01-01T00:00:00.000Z"), E("EndTime", "2029-01-01T00:00:00.000Z"))))),
            ("availability bad time", RR(["reatest2@contoso.com"], RO(E("Availability", E("StartTime", "x"), E("EndTime", "y"))))),
            ("availability unknown", RR(["nobody-here@contoso.com"], RO(E("Availability", E("StartTime", tm), E("EndTime", te))))),
            ("picture", RR(["reatest2@contoso.com"], RO(E("Picture", E("MaxSize", "1000"), E("MaxPictures", "3"))))),
            ("picture zero", RR(["reatest2@contoso.com"], RO(E("Picture", E("MaxSize", "0"), E("MaxPictures", "0"))))),
            ("all options", RR(["reatest2@contoso.com"], RO(E("CertificateRetrieval", "3"), E("MaxCertificates", "9"), E("MaxAmbiguousRecipients", "2"),
                                                              E("Availability", E("StartTime", tm), E("EndTime", te)), E("Picture", E("MaxSize", "100"), E("MaxPictures", "1"))))),
            ("two recipients", RR(["reatest1@contoso.com", "reatest2@contoso.com"])),
            ("two plus unknown", RR(["reatest1@contoso.com", "nobody-here@contoso.com", "reatest2"])),
            ("by alias", RR(["reatest2"])),
            ("by display name", RR(["REA Test reatest2"])),
            ("with spaces", RR(["  reatest2@contoso.com  "])),
            ("upper case", RR(["REATEST2@CONTOSO.COM"])),
            ("duplicate", RR(["reatest2@contoso.com", "reatest2@contoso.com"])),
            ("not an address", RR(["a@b@c"])),
            ("external address", RR(["someone@example.org"])),
            ("21 recipients", RR([f"u{i}@contoso.com" for i in range(21)])),
            ("empty to", RR([""])),
            ("two options", RR(["reatest2@contoso.com"], RO(E("MaxAmbiguousRecipients", "1")), RO(E("MaxAmbiguousRecipients", "2")))),
            ("distribution list", RR(["Discovery Search Mailbox"])),
        ]
        for label, b in cases:
            out.append(f"{ver} {label}: " + view(ep.request("ResolveRecipients", b, device=device, ver=ver), keep=keep))
    return lines(out)


@scenario("ext", "getitemestimate options")
def _(ep, device):
    inbox, sid, ref, lid, device = fixture(ep)
    ids = folder_ids(ep, device)
    out = []
    k = decode(ep.request("Sync", sync_body("0", inbox), device=device).content).find("Collections").find("Collection").get("SyncKey")

    def gie(key, cid, *extra, cls=None):
        return E("GetItemEstimate:GetItemEstimate", E("Collections", E("Collection", E("AirSync:SyncKey", key), E("GetItemEstimate:CollectionId", cid), *extra)))
    for ver in ("14.1", "16.1"):
        k = decode(ep.request("Sync", sync_body("0", inbox), device=device, ver=ver).content).find("Collections").find("Collection").get("SyncKey")
        for label, extra in [("filter 0", [E("AirSync:Options", E("FilterType", "0"))]), ("filter 3", [E("AirSync:Options", E("FilterType", "3"))]),
                             ("filter 9", [E("AirSync:Options", E("FilterType", "9"))]), ("class", [E("AirSync:Options", E("Class", "Email"))]),
                             ("conv mode", [E("AirSync:ConversationMode", "1")]), ("two options", [E("AirSync:Options", E("FilterType", "1")), E("AirSync:Options", E("Class", "Email"))])]:
            out.append(f"{ver} {label}: " + view(ep.request("GetItemEstimate", gie(k, inbox, *extra), device=device, ver=ver), keep=("Estimate",)))
        out.append(f"{ver} calendar: " + view(ep.request("GetItemEstimate", gie("0", ids["Calendar"]), device=device, ver=ver), keep=("Estimate",)))
        out.append(f"{ver} two collections: " + view(ep.request("GetItemEstimate", E("GetItemEstimate:GetItemEstimate", E("Collections",
                  E("Collection", E("AirSync:SyncKey", k), E("GetItemEstimate:CollectionId", inbox)), E("Collection", E("AirSync:SyncKey", "0"), E("GetItemEstimate:CollectionId", ids["Calendar"])))), device=device, ver=ver), keep=("Estimate",)))
    return lines(out)


@scenario("ext", "itemoperations fetch")
def _(ep, device):
    inbox, sid, ref, lid, device = fixture(ep)
    out = []
    IO = lambda *c: E("ItemOperations:ItemOperations", *c)  # noqa: E731
    keep = ("Status", "Class", "Subject", "Type", "ContentType", "Total", "Range", "Name", "ContentDisposition")
    for ver in ("14.1", "16.1"):
        fe = lambda *c: E("Fetch", E("Store", "Mailbox"), *c)  # noqa: E731
        cases = [
            ("by id", IO(fe(E("AirSync:CollectionId", inbox), E("AirSync:ServerId", sid)))),
            ("by id + bodypref", IO(fe(E("AirSync:CollectionId", inbox), E("AirSync:ServerId", sid), E("Options", E("AirSyncBase:BodyPreference", E("Type", "1"), E("TruncationSize", "10")))))),
            ("by id + html", IO(fe(E("AirSync:CollectionId", inbox), E("AirSync:ServerId", sid), E("Options", E("AirSyncBase:BodyPreference", E("Type", "2"), E("AllOrNone", "1"))))),),
            ("by id + mime", IO(fe(E("AirSync:CollectionId", inbox), E("AirSync:ServerId", sid), E("Options", E("AirSync:MIMESupport", "2"), E("AirSyncBase:BodyPreference", E("Type", "4")))))),
            ("by id + schema", IO(fe(E("AirSync:CollectionId", inbox), E("AirSync:ServerId", sid), E("Options", E("Schema", E("Email:Subject")))))),
            ("by id, wrong collection", IO(fe(E("AirSync:CollectionId", "999999"), E("AirSync:ServerId", sid)))),
            ("by id, no collection", IO(fe(E("AirSync:ServerId", sid)))),
            ("by id, no server id", IO(fe(E("AirSync:CollectionId", inbox)))),
            ("by long id", IO(fe(E("Search:LongId", lid or "x")))),
            ("by long id bad", IO(fe(E("Search:LongId", "garbage")))),
            ("by long id + bodypref", IO(fe(E("Search:LongId", lid or "x"), E("Options", E("AirSyncBase:BodyPreference", E("Type", "1")))))),
            ("by file ref", IO(E("Fetch", E("Store", "Mailbox"), E("AirSyncBase:FileReference", ref or "x")))),
            ("by file ref bad", IO(E("Fetch", E("Store", "Mailbox"), E("AirSyncBase:FileReference", "bogus")))),
            ("by file ref range", IO(E("Fetch", E("Store", "Mailbox"), E("AirSyncBase:FileReference", ref or "x"), E("Options", E("Range", "0-4"))))),
            ("by file ref range past end", IO(E("Fetch", E("Store", "Mailbox"), E("AirSyncBase:FileReference", ref or "x"), E("Options", E("Range", "100-200"))))),
            ("by file ref bad range", IO(E("Fetch", E("Store", "Mailbox"), E("AirSyncBase:FileReference", ref or "x"), E("Options", E("Range", "5-2"))))),
            ("two fetches", IO(fe(E("AirSync:CollectionId", inbox), E("AirSync:ServerId", sid)), fe(E("AirSync:CollectionId", inbox), E("AirSync:ServerId", inbox + ":99999")))),
            ("store DocumentLibrary", IO(E("Fetch", E("Store", "DocumentLibrary"), E("Search:LongId", "x")))),
            ("store bogus", IO(E("Fetch", E("Store", "Bogus"), E("AirSync:CollectionId", inbox), E("AirSync:ServerId", sid)))),
            ("no store", IO(E("Fetch", E("AirSync:CollectionId", inbox), E("AirSync:ServerId", sid)))),
            ("fetch + empty", IO(fe(E("AirSync:CollectionId", inbox), E("AirSync:ServerId", sid)), E("EmptyFolderContents", E("AirSync:CollectionId", "999999")))),
        ]
        for label, b in cases:
            r = ep.request("ItemOperations", b, device=device, ver=ver)
            s = view(r, keep=keep)
            out.append(f"{ver} {label}: " + s.replace(WORD, "W").replace(TOKEN, "T"))
    return lines(out)


@scenario("ext", "itemoperations empty and move")
def _(ep, device):
    ids = folder_ids(ep, device)
    inbox, sid, ref, lid, device = fixture(ep)
    out = []
    IO = lambda *c: E("ItemOperations:ItemOperations", *c)  # noqa: E731
    EF = lambda cid, *c: E("EmptyFolderContents", E("AirSync:CollectionId", cid), *c)  # noqa: E731
    for ver in ("14.1", "16.1"):
        cases = [
            ("empty unknown", IO(EF("999999"))),
            ("empty nonnumeric", IO(EF("abc"))),
            ("empty Calendar nothing to delete?", IO(EF(ids["Journal"]))),
            ("empty Deleted Items", IO(EF(ids["Deleted Items"]))),
            ("empty with options", IO(EF(ids["Deleted Items"], E("Options", E("DeleteSubFolders"))))),
            ("empty Junk", IO(EF(ids["Junk Email"], E("Options", E("DeleteSubFolders"))))),
            ("empty Drafts", IO(EF(ids["Drafts"]))),
            ("empty no collection", IO(E("EmptyFolderContents"))),
            ("empty two", IO(EF(ids["Journal"]), EF(ids["Notes"]))),
            ("empty hierarchy root", IO(EF("0"))),
            ("move bad", IO(E("Move", E("ConversationId", "garbage"), E("DstFldId", ids["Drafts"])))),
            ("move no dst", IO(E("Move", E("ConversationId", "garbage")))),
            ("move unknown dst", IO(E("Move", E("ConversationId", "garbage"), E("DstFldId", "999999")))),
            ("move always", IO(E("Move", E("ConversationId", "garbage"), E("DstFldId", ids["Drafts"]), E("Options", E("MoveAlways"))))),
            ("unknown op", IO(E("Bogus"))),
        ]
        for label, b in cases:
            out.append(f"{ver} {label}: " + view(ep.request("ItemOperations", b, device=device, ver=ver), keep=("Status",)))
    return lines(out)


@scenario("ext", "settings variants")
def _(ep, device):
    out = []
    ST = lambda *c: E("Settings:Settings", *c)  # noqa: E731
    keep = ("OofState", "Status", "Enabled", "BodyType", "SmtpAddress", "PrimarySmtpAddress", "AccountName", "UserDisplayName", "SendDisabled")
    for ver in ("14.1", "16.1"):
        cases = [
            ("userinfo get", ST(E("UserInformation", E("Get")))),
            ("userinfo set", ST(E("UserInformation", E("Set")))),
            ("userinfo empty", ST(E("UserInformation"))),
            ("devinfo full", ST(E("DeviceInformation", E("Set", E("Model", "iPhone14,2"), E("IMEI", "123456789012345"), E("FriendlyName", "Test phone"), E("OS", "iOS 17.4"),
                                                         E("OSLanguage", "en"), E("PhoneNumber", "555"), E("MobileOperator", "op"), E("UserAgent", "Apple-iPhone14C2/2104.100"), E("EnableOutboundSMS", "0"))))),
            ("devinfo get", ST(E("DeviceInformation", E("Get")))),
            ("devinfo empty set", ST(E("DeviceInformation", E("Set")))),
            ("devinfo bad order", ST(E("DeviceInformation", E("Set", E("OS", "x"), E("Model", "y"))))),
            ("devinfo + userinfo", ST(E("DeviceInformation", E("Set", E("Model", "m"))), E("UserInformation", E("Get")))),
            ("userinfo + oof", ST(E("UserInformation", E("Get")), E("Oof", E("Get", E("BodyType", "HTML"))))),
            ("rights get", ST(E("RightsManagementInformation", E("Get")))),
            ("rights set", ST(E("RightsManagementInformation", E("Set")))),
            ("oof get html", ST(E("Oof", E("Get", E("BodyType", "HTML"))))),
            ("oof get text", ST(E("Oof", E("Get", E("BodyType", "Text"))))),
            ("oof get bad type", ST(E("Oof", E("Get", E("BodyType", "XYZ"))))),
            ("oof get no type", ST(E("Oof", E("Get")))),
            ("oof set disabled", ST(E("Oof", E("Set", E("OofState", "0"))))),
            ("oof get after", ST(E("Oof", E("Get", E("BodyType", "TEXT"))))),
            ("oof set bad state", ST(E("Oof", E("Set", E("OofState", "7"))))),
            ("oof set enabled no messages", ST(E("Oof", E("Set", E("OofState", "1"))))),
            ("oof set time-based bad window", ST(E("Oof", E("Set", E("OofState", "2"), E("StartTime", "2027-02-01T00:00:00.000Z"), E("EndTime", "2027-01-01T00:00:00.000Z"))))),
            ("oof set time-based past", ST(E("Oof", E("Set", E("OofState", "2"), E("StartTime", "2020-01-01T00:00:00.000Z"), E("EndTime", "2020-01-02T00:00:00.000Z"))))),
            ("oof set message", ST(E("Oof", E("Set", E("OofState", "0"), E("OofMessage", E("AppliesToInternal"), E("Enabled", "1"), E("ReplyMessage", "away"), E("BodyType", "TEXT")))))),
            ("oof get message", ST(E("Oof", E("Get", E("BodyType", "TEXT"))))),
            ("oof set clear", ST(E("Oof", E("Set", E("OofState", "0"), E("OofMessage", E("AppliesToInternal"), E("Enabled", "0"), E("ReplyMessage", ""), E("BodyType", "TEXT")))))),
            ("oof get both", ST(E("Oof", E("Get", E("BodyType", "TEXT")), E("Set", E("OofState", "0"))))),
            ("devpass", ST(E("DevicePassword", E("Set", E("Password", "x"))))),
            ("devpass get", ST(E("DevicePassword", E("Get")))),
            ("unknown child", ST(E("Bogus"))),
            ("empty", ST()),
            ("rules", ST(E("Rules"))),
        ]
        for label, b in cases:
            out.append(f"{ver} {label}: " + view(ep.request("Settings", b, device=device, ver=ver), keep=keep))
    return lines(out)


@scenario("ext", "provision phases", shared=False)
def _(ep, device):
    out = []
    PV = lambda *c: E("Provision:Provision", *c)  # noqa: E731
    keep = ("Status", "PolicyType", "PolicyKey", "AllowSimpleDevicePassword", "RemoteWipe")
    for ver in ("14.1", "16.1", "12.1"):
        dev = device + ver.replace(".", "")
        pol = lambda t: E("Policies", E("Policy", E("PolicyType", t)))  # noqa: E731
        di = E("Settings:DeviceInformation", E("Settings:Set", E("Settings:Model", "iPhone"), E("Settings:OS", "iOS 17")))
        r1 = ep.request("Provision", PV(pol("MS-EAS-Provisioning-WBXML")), device=dev, ver=ver)
        out.append(f"{ver} phase 1: " + view(r1, keep=("Status", "PolicyType")) + " | policy children " + str(_policy_shape(r1)))
        key = None
        try:
            key = decode(r1.content).find("Policies").find("Policy").get("PolicyKey")
        except Exception:  # noqa: BLE001
            pass
        out.append(f"{ver} phase 2: " + view(ep.request("Provision", PV(E("Policies", E("Policy", E("PolicyType", "MS-EAS-Provisioning-WBXML"), E("PolicyKey", key or "1"), E("Status", "1")))), device=dev, ver=ver), keep=("Status", "PolicyType")))
        out.append(f"{ver} phase 2 status 2: " + view(ep.request("Provision", PV(E("Policies", E("Policy", E("PolicyType", "MS-EAS-Provisioning-WBXML"), E("PolicyKey", key or "1"), E("Status", "2")))), device=dev, ver=ver), keep=("Status", "PolicyType")))
        out.append(f"{ver} phase 2 bad key: " + view(ep.request("Provision", PV(E("Policies", E("Policy", E("PolicyType", "MS-EAS-Provisioning-WBXML"), E("PolicyKey", "123"), E("Status", "1")))), device=dev, ver=ver), keep=("Status", "PolicyType")))
        out.append(f"{ver} xml type: " + view(ep.request("Provision", PV(pol("MS-WAP-Provisioning-XML")), device=dev, ver=ver), keep=("Status", "PolicyType")))
        out.append(f"{ver} bogus type: " + view(ep.request("Provision", PV(pol("Bogus")), device=dev, ver=ver), keep=("Status", "PolicyType")))
        out.append(f"{ver} with device info: " + view(ep.request("Provision", PV(di, pol("MS-EAS-Provisioning-WBXML")), device=dev, ver=ver), keep=("Status", "PolicyType")))
        out.append(f"{ver} remote wipe ack: " + view(ep.request("Provision", PV(E("RemoteWipe", E("Status", "1"))), device=dev, ver=ver), keep=("Status",)))
        out.append(f"{ver} no policies: " + view(ep.request("Provision", PV(), device=dev, ver=ver), keep=("Status",)))
        out.append(f"{ver} two policies: " + view(ep.request("Provision", PV(E("Policies", E("Policy", E("PolicyType", "MS-EAS-Provisioning-WBXML")), E("Policy", E("PolicyType", "MS-EAS-Provisioning-WBXML")))), device=dev, ver=ver), keep=("Status",)))
        out.append(f"{ver} empty policy: " + view(ep.request("Provision", PV(E("Policies", E("Policy"))), device=dev, ver=ver), keep=("Status",)))
    return lines(out)


def _policy_shape(r):
    try:
        d = decode(r.content)
        p = d.find("Policies").find("Policy").find("Data")
        if p is None:
            return "no Data"
        ep_ = p.find("EASProvisionDoc")
        return [(c.tag, c.text) for c in ep_.children if hasattr(c, "tag")] if ep_ is not None else [c.tag for c in p.children if hasattr(c, "tag")]
    except Exception as e:  # noqa: BLE001
        return f"? {e}"


@scenario("ext", "validatecert")
def _(ep, device):
    out = []
    VC = lambda *c: E("ValidateCert:ValidateCert", *c)  # noqa: E731
    junk = b"\x30\x03\x02\x01\x01"
    for ver in ("14.1", "16.1"):
        cases = [
            ("garbage cert", VC(E("Certificates", E("Certificate", junk)))),
            ("garbage cert + chain", VC(E("CertificateChain", E("Certificate", junk)), E("Certificates", E("Certificate", junk)))),
            ("check crl", VC(E("Certificates", E("Certificate", junk)), E("CheckCrl", "1"))),
            ("no certs", VC()),
            ("empty certs", VC(E("Certificates"))),
            ("chain only", VC(E("CertificateChain", E("Certificate", junk)))),
            ("two certs", VC(E("Certificates", E("Certificate", junk), E("Certificate", junk)))),
            ("empty cert", VC(E("Certificates", E("Certificate", b"")))),
            ("text cert", VC(E("Certificates", E("Certificate", "AAAA")))),
        ]
        for label, b in cases:
            out.append(f"{ver} {label}: " + view(ep.request("ValidateCert", b, device=device, ver=ver), keep=("Status",)))
    return lines(out)


@scenario("ext", "find")
def _(ep, device):
    inbox, sid, ref, lid, device = fixture(ep)
    out = []
    keep = ("Status", "Total", "Range", "Class", "Subject", "Preview", "HasAttachments", "DisplayTo", "From", "SearchId")

    def F(q, *opts, cid=inbox, cls="Email"):
        return E("Find:Find", E("SearchId", "S1"), E("ExecuteSearch", E("MailBoxSearchCriterion", E("Query", E("AirSync:Class", cls), E("AirSync:CollectionId", cid), E("FreeText", q)), *opts)))
    for ver in ("16.1", "16.0", "14.1"):
        cases = [
            ("word", F(WORD, E("Options", E("Range", "0-9")))),
            ("no options", F(WORD)),
            ("deep", F(WORD, E("Options", E("Range", "0-9"), E("DeepTraversal")))),
            ("rebuild", F(WORD, E("Options", E("Range", "0-9"), E("RebuildResults")))),
            ("range 0-0", F(WORD, E("Options", E("Range", "0-0")))),
            ("range 5-1", F(WORD, E("Options", E("Range", "5-1")))),
            ("no match", F("qqxxyy" + C.RUN, E("Options", E("Range", "0-9")))),
            ("bodypref", F(WORD, E("Options", E("Range", "0-9"), E("AirSyncBase:BodyPreference", E("Type", "1"))))),
            ("unknown collection", F(WORD, E("Options", E("Range", "0-9")), cid="999999")),
            ("calendar class", F(WORD, E("Options", E("Range", "0-9")), cls="Calendar")),
            ("gal", E("Find:Find", E("SearchId", "S2"), E("ExecuteSearch", E("GALSearchCriterion", E("Query", "reatest"), E("Options", E("Range", "0-9")))))),
            ("gal picture", E("Find:Find", E("SearchId", "S2"), E("ExecuteSearch", E("GALSearchCriterion", E("Query", "reatest"), E("Options", E("Range", "0-9"), E("Picture", E("MaxSize", "100"), E("MaxPictures", "1"))))))),
            ("gal no match", E("Find:Find", E("SearchId", "S2"), E("ExecuteSearch", E("GALSearchCriterion", E("Query", "zzzznone"), E("Options", E("Range", "0-9")))))),
            ("no searchid", E("Find:Find", E("ExecuteSearch", E("MailBoxSearchCriterion", E("Query", E("AirSync:Class", "Email"), E("AirSync:CollectionId", inbox), E("FreeText", WORD)))))),
            ("no execute", E("Find:Find", E("SearchId", "S3"))),
            ("empty", E("Find:Find")),
            ("empty query", F("", E("Options", E("Range", "0-9")))),
        ]
        for label, b in cases:
            out.append(f"{ver} {label}: " + view(ep.request("Find", b, device=device, ver=ver), keep=keep).replace(WORD, "W").replace(TOKEN, "T"))
    return lines(out)


@scenario("ext", "moveitems edge cases", serial=True)
def _(ep, device):
    inbox, sid, ref, lid, device = fixture(ep)
    ids = folder_ids(ep, device)
    out = []
    M = lambda *mv: E("Move:MoveItems", *[E("Move", E("SrcMsgId", s), E("SrcFldId", f), E("DstFldId", d)) for s, f, d in mv])  # noqa: E731
    for ver in ("14.1", "16.1"):
        cases = [
            ("src folder unknown", M((sid, "999999", ids["Drafts"]))),
            ("src non-numeric", M(("abc", inbox, ids["Drafts"]))),
            ("dst calendar", M((sid, inbox, ids["Calendar"]))),
            ("dst contacts", M((sid, inbox, ids["Contacts"]))),
            ("mismatched src folder", M((ids["Drafts"] + ":1", inbox, ids["Sent Items"]))),
            ("two same", M((inbox + ":888", inbox, ids["Drafts"]), (inbox + ":888", inbox, ids["Drafts"]))),
            ("dst zero", M((sid, inbox, "0"))),
            ("empty ids", M(("", "", ""))),
            ("dst is src", M((sid, inbox, inbox))),
        ]
        for label, b in cases:
            out.append(f"{ver} {label}: " + view(ep.request("MoveItems", b, device=device, ver=ver)))
    # real round trip on the fixture message: Inbox -> Drafts -> Inbox
    r = ep.request("MoveItems", M((sid, inbox, ids["Drafts"])), device=device)
    out.append("move to drafts: " + view(r))
    try:
        new = decode(r.content).find("Response").get("DstMsgId")
        out.append("move back: " + view(ep.request("MoveItems", M((new, ids["Drafts"], inbox)), device=device)))
        out.append("move old id again: " + view(ep.request("MoveItems", M((sid, inbox, ids["Drafts"])), device=device)))
    except Exception as e:  # noqa: BLE001
        out.append(f"move back skipped {e}")
    return lines(out)


def main():
    eps = []
    orig = C.Endpoint.__init__

    def init(self, *a, **k):
        orig(self, *a, **k)
        eps.append(self)
    C.Endpoint.__init__ = init
    try:
        return C.main()
    finally:
        for ep in eps:
            try:
                cleanup_fixture(ep)
            except Exception as e:  # noqa: BLE001
                print("cleanup failed:", e)


if __name__ == "__main__":
    sys.exit(main())
