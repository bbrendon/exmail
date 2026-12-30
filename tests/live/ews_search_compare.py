#!/usr/bin/env python3
"""Outlook's search (ExecuteSearch and its session calls): the same items and requests on the lab and on a local exmail.

Usage: tests/e2e/.venv/bin/python tests/live/ews_search_compare.py [--bin target/debug/exmail]

Creates six items with a random word on both sides, waits for the lab's index (about a minute), then compares per query
the subjects found and the search terms, per request the shape of the answer (elements in order, attributes), and the
error answers. Everything created on the lab is deleted at the end. Exit status 0: no difference.
Known (2026-12-29): the terms of the malformed `received:>=<date>`, `subject:="word"` (the lab finds nothing, exmail the
subject; no client is known to write it), and `OutlookItemId` with ReturnAdditionalIds (Outlook
does not ask for it).
"""
import argparse
import html
import os
import re
import sys
import time
import uuid
from concurrent.futures import ThreadPoolExecutor

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as c  # noqa: E402

SID = str(uuid.uuid4())
SAVE = 'MessageDisposition="SaveOnly"'


def items(t):
    msg = lambda subject, body, extra="": f"<t:Subject>{subject}</t:Subject>{extra}<t:Body BodyType=\"Text\">{body} {t}</t:Body>"  # noqa: E731
    cat = "<t:Categories><t:String>Red zz</t:String></t:Categories>"
    flag = "<t:Flag><t:FlagStatus>Flagged</t:FlagStatus><t:StartDate>2026-12-29T00:00:00Z</t:StartDate><t:DueDate>2026-12-30T00:00:00Z</t:DueDate></t:Flag>"
    return [
        ("drafts", "Message", msg(f"ZZ {t} flagged", "one two three four five", cat) + flag, SAVE),
        ("deleteditems", "Message", msg(f"ZZ {t} deleted", "x"), SAVE),
        ("drafts", "Message", msg(f"RE: ZZ {t} reply", "line1\n\nline2"), SAVE),
        ("calendar", "CalendarItem", msg(f"ZZ {t} appt", "x") + "<t:Start>2026-12-30T10:00:00Z</t:Start><t:End>2026-12-30T11:00:00Z</t:End>", 'SendMeetingInvitations="SendToNone"'),
        ("contacts", "Contact", f"<t:FileAs>ZZ {t} person</t:FileAs><t:GivenName>{t}</t:GivenName><t:Surname>person</t:Surname>", ""),
        ("tasks", "Task", msg(f"ZZ {t} task", "x"), ""),
    ]


def create(side, t):
    made = []
    for folder, kind, inner, attr in items(t):
        x = side.post(f'<m:CreateItem {attr}><m:SavedItemFolderId><t:DistinguishedFolderId Id="{folder}"/></m:SavedItemFolderId>'
                      f"<m:Items><t:{kind}>{inner}</t:{kind}></m:Items></m:CreateItem>").text
        ids = re.findall(r'ItemId Id="([^"]+)"', x)
        if not ids:
            print("CREATE FAILED", side.name, kind, x[-400:])
        made += ids
    return made


def search(q, scope="msgfolderroot", types="MailItems", n=25, off=0, extra="", sid=SID, idf="HexEntryId", tail=""):
    q = q.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
    folder = f'<t:FolderScope><t:WellKnownFolder Id="{scope}"/></t:FolderScope>' if scope else ""
    return (f"<m:ExecuteSearch><m:ApplicationId>Outlook</m:ApplicationId><m:Scenario>MailSearch</m:Scenario><m:SearchSessionId>{sid}</m:SearchSessionId>"
            f"<m:SearchScope><t:PrimaryMailboxSearchScope>{folder}<t:IsDeepTraversal>true</t:IsDeepTraversal></t:PrimaryMailboxSearchScope></m:SearchScope>"
            f"<m:Query>{q}</m:Query><m:IdFormat>{idf}</m:IdFormat>{extra}<m:ItemTypes>{types}</m:ItemTypes><m:ResultRowOffset>{off}</m:ResultRowOffset>"
            f"<m:ResultRowCount>{n}</m:ResultRowCount><m:MaxResultsCountHint>250</m:MaxResultsCountHint><m:PropertySetName>Outlook16</m:PropertySetName>{tail}</m:ExecuteSearch>")


def scoped(q, kind, inner=""):
    return re.sub(r"<m:SearchScope>.*</m:SearchScope>", f"<m:SearchScope><t:{kind}SearchScope>{inner}</t:{kind}SearchScope></m:SearchScope>", search(q))


def found(x, t):
    subs = sorted(s.replace(t, "TOK") for s in re.findall(r"<Item xsi:type=.*?<Subject>([^<]*)", x, re.S) if t in s)
    terms = sorted(w.replace(t, "TOK") for w in re.findall(r"<SearchTerm>([^<]*)", x))
    return re.findall(r"<ResponseCode>(\w+)", x), subs, terms


def shape(x):
    """The element names in order with their attribute names; telemetry left out."""
    body = x[x.find("<s:Body"):]
    body = re.sub(r"<DiagnosticsData.*?</DiagnosticsData>|<DiagnosticsData[^>]*/>", "", body, flags=re.S)
    return [m.group(1) + "".join(sorted(" " + a for a in re.findall(r' ([\w:]+)="', m.group(2)))) for m in re.finditer(r"<([\w:]+)((?: [^<>]*?)?)/?>", body)]


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--bin", default=os.path.join(c.ROOT, "target/debug/exmail"))
    a = ap.parse_args()
    t = "zzq" + uuid.uuid4().hex[:7]
    lab = c.lab_side()
    srv, _ = c.start_local(a.bin)
    local = c.local_side(f"https://127.0.0.1:{c.PORT}/EWS/Exchange.asmx")
    ask = lambda side, body: side.post(body, version="Exchange2015").text  # noqa: E731
    norm = lambda v: [html.unescape(z) for z in v]  # noqa: E731
    bad = total = 0
    made = []
    try:
        made = create(lab, t)
        create(local, t)
        start = time.time()
        while len(found(ask(lab, search(t)), t)[1]) < 3 and time.time() - start < 150:
            time.sleep(4)
        print(f"lab index ready after {time.time() - start:.0f} s")
        found_cases = {q: search(q) for q in [
            t, f"{t} category:red", f'{t} category:"Red zz"', f"{t} category:(red zz)", f"{t} isflagged:true", f"{t} NOT isflagged:true", f"{t} hasflag:true",
            f'{t} received:"this week"', f'{t} received:"last month"', f'{t} received:"last week"', f"{t} received:>=2026-12-28", f"{t} sent:today", f"{t} received:today",
            f'{t} subject:"{t} flagged"', f"{t} subject:flag", f"{t} subject=flagged", f"{t} size<100", f"{t} size>1", f"{t} kind:tasks", f"{t} kind:(tasks OR meetings)",
            f"{t} importance:normal", f"{t} importance:high", f"({t} subject:flagged) OR ({t} subject:reply)", f"{t} subject:(flagged reply)", f"+{t} +flagged", f"{t} -flagged",
            f"{t} flagged OR reply", f"subject:{t}", f"{t} categories:red", f"{t} itemclass:ipm.task", f"{t} subject:", f"{t} bogus:flagged", f"{t} hasattachment:true",
            f"({t}", f'"{t} flag', f"{t[1:]}", f"{t} two and three", f'{t} "two three"', f'{t} "three two"', f"{t} body:line2", f"{t} from:nobody", f"{t} red", f"{t} internetmessageid:abc", f"{t} two NEAR(3) five",
            f"{t} isread:true", f"{t} received>=2026-12-01", f"{t} received<2026-12-01", f"{t} received:2026-12-01..2027-12-31"]}
        found_cases |= {
            "IncludeDeleted": search(t, extra="<m:IncludeDeleted>true</m:IncludeDeleted>"), "scope deleteditems": search(t, scope="deleteditems"),
            "scope calendar": search(t, scope="calendar"), "no FolderScope": search(t, scope=None), "types MessageItems": search(t, types="MessageItems"),
        }
        session = f"<m:SearchSessionId>{SID}</m:SearchSessionId>"
        scope = "<m:SearchScope><t:PrimaryMailboxSearchScope><t:IsDeepTraversal>true</t:IsDeepTraversal></t:PrimaryMailboxSearchScope></m:SearchScope>"
        nil = str(uuid.UUID(int=0))
        shape_cases = {
            "row (flag, category)": search(f"{t} subject:flagged"), "row (reply)": search(f"{t} subject:reply"), "row (task)": search(f"{t} kind:tasks"),
            "row (EWS ids)": search(f"{t} subject:reply", idf="EwsId"), "row (additional ids)": search(f"{t} subject:reply", idf="EwsId", tail="<m:ReturnAdditionalIds>true</m:ReturnAdditionalIds>"),
            "nothing found": search(f"{t} nosuchword"), "empty query": search(""), "star": search("*"), "count 0": search(t, n=0), "offset 1001": search(t, off=1001),
            "start": f"<m:StartSearchSession>{session}<m:WarmupOptions>All</m:WarmupOptions><m:SuggestionTypes>Keywords People</m:SuggestionTypes>{scope}<m:IdFormat>HexEntryId</m:IdFormat><m:ApplicationId>Outlook</m:ApplicationId></m:StartSearchSession>",
            "suggest": f"<m:GetSearchSuggestions>{session}<m:Query>{t}</m:Query><m:SuggestionTypes>Keywords People</m:SuggestionTypes><m:MaxSuggestionsCountPerSuggestionType>6</m:MaxSuggestionsCountPerSuggestionType></m:GetSearchSuggestions>",
            "end": f"<m:EndSearchSession>{session}</m:EndSearchSession>",
            "nil session": search(t, sid=nil), "item types None": search(t, types="None"), "count -1": search(t, n=-1), "offset -1": search(t, off=-1), "id format": search(t, idf="StoreId"),
            "large archive": scoped(t, "LargeArchive"), "single archive": scoped(t, "SingleLargeArchive"), "group": scoped(t, "Group"), "OneDrive": scoped(t, "OneDrive"), "custom": scoped(t, "Custom"),
            "archive folder": scoped(t, "SingleLargeArchive", '<t:FolderScope><t:WellKnownFolder Id="msgfolderroot"/></t:FolderScope>'),
            "archive guid": scoped(t, "SingleLargeArchive", f"<t:MailboxGuid>{SID}</t:MailboxGuid>"),
        }
        with ThreadPoolExecutor(4) as pool:
            jobs = [(n, b, pool.submit(ask, lab, b), pool.submit(ask, local, b)) for n, b in (found_cases | shape_cases).items()]
            for name, _, x, y in jobs:
                x, y = x.result(), y.result()
                total += 1
                diffs = []
                if name in found_cases and found(x, t) != found(y, t):
                    diffs.append(("found", found(x, t), found(y, t)))
                if name in shape_cases:
                    if shape(x) != shape(y):
                        sx, sy = shape(x), shape(y)
                        at = next((i for i, (p, q) in enumerate(zip(sx, sy)) if p != q), min(len(sx), len(sy)))
                        diffs.append((f"shape at {at}", sx[max(0, at - 1):at + 4], sy[max(0, at - 1):at + 4]))
                    for tag in ["MessageText", "ResponseCode", "MoreResultsAvailable", "SearchResultsCount", "ItemClass", "Sensitivity", "Importance", "IsDraft", "HasAttachments", "Preview", "IconIndex", "FlagStatus", "Value", "RoutingType", "IsRead", "StartDate", "DueDate"]:
                        p, q = (re.findall(rf"<{tag}(?: [^>]*)?>([^<]*)", z.replace(t, "TOK")) for z in (x, y))
                        if norm(p) != norm(q):
                            diffs.append((tag, p, q))
                if diffs:
                    bad += 1
                for what, p, q in diffs:
                    print(f"DIFF {name.replace(t, 'TOK')}: {what}\n   lab   {p}\n   local {q}")
        print(f"{total} requests, {bad} differ")
    finally:
        srv.terminate()
        if made:
            x = lab.post('<m:DeleteItem DeleteType="HardDelete" SendMeetingCancellations="SendToNone" AffectedTaskOccurrences="AllOccurrences"><m:ItemIds>'
                         + "".join(f'<t:ItemId Id="{i}"/>' for i in made) + "</m:ItemIds></m:DeleteItem>").text
            print(f"lab items deleted: {x.count('NoError')} of {len(made)}")
    return bool(bad)


if __name__ == "__main__":
    sys.exit(main())
