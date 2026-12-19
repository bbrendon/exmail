#!/usr/bin/env python3
"""EWS GetItem of received meeting messages (request, response, cancellation) on the lab and a local exmail: the header related
properties with AllProperties and with explicit paths, each answer reduced to element names and masked values, lab and exmail side by side.

Usage: tests/e2e/.venv/bin/python tests/live/ews_probe_meeting_headers.py [--bin target/debug/exmail] [--save out.txt]
Test items carry the ZZ prefix and are removed at the end (E.sweep).
"""
import argparse
import difflib
import html
import os
import re
import shutil
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E  # noqa: E402

HDR_PATHS = ["item:InternetMessageHeaders", "message:InternetMessageId", "message:References", "message:InReplyTo", "item:ConversationTopic",
             "message:ConversationIndex", "message:From", "message:Sender", "message:ReplyTo", "item:ItemClass", "message:IsRead",
             "item:MimeContent", "item:Size", "message:ReceivedBy", "message:ReceivedRepresenting", "calendar:UID", "meeting:AssociatedCalendarItemId",
             "meeting:ResponseType", "meeting:IsDelegated", "meeting:IsOutOfDate"]
REQ = ('<m:GetItem><m:ItemShape><t:BaseShape>{}</t:BaseShape><t:AdditionalProperties>{}</t:AdditionalProperties></m:ItemShape>'
       '<m:ItemIds><t:ItemId Id="{}"/></m:ItemIds></m:GetItem>')


def mask(v):
    v = html.unescape(v).replace("\r", "").replace("\n", "\\n")
    v = re.sub(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", "<guid>", v, flags=re.I)
    v = re.sub(r"<[0-9a-f]{32}@[^>]*>", "<msgid>", v)
    v = re.sub(r"\d{4}-\d\d-\d\dT[\d:.]+Z?", "<time>", v)
    v = re.sub(r"[A-Za-z0-9+/=_-]{40,}", "<blob>", v)
    return v[:110]


def reduce(xml):
    out = []
    for m in re.finditer(r'<(t:[A-Za-z]+)((?: [^>]*)?)>([^<]*)', xml):
        tag, attrs, val = m.groups()
        if tag in ("t:Message", "t:MeetingRequest", "t:MeetingResponse", "t:MeetingCancellation"):
            out.append(tag)
            continue
        name = re.search(r'HeaderName="([^"]*)"', attrs)
        out.append(f"{tag}{'[' + name.group(1) + ']' if name else ''}={mask(val)}" if val.strip() or name else tag)
    return out


def probe(side, label, iid):
    res = {}
    res["AllProperties"] = reduce(side.post(REQ.format("AllProperties", "", iid)).text)
    for p in HDR_PATHS:
        res[p] = reduce(side.post(REQ.format("IdOnly", f'<t:FieldURI FieldURI="{p}"/>', iid)).text)
    res["indexed Received+Thread-Topic"] = reduce(side.post(REQ.format(
        "IdOnly", '<t:IndexedFieldURI FieldURI="item:InternetMessageHeader" FieldIndex="Received"/><t:IndexedFieldURI FieldURI="item:InternetMessageHeader" FieldIndex="Thread-Topic"/>', iid)).text)
    return res


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.path.join(E.ROOT, "target", "debug", "exmail"))
    ap.add_argument("--save")
    a = ap.parse_args()
    lab = E.lab_side()
    lab.other = E.lab_other_side()
    srv, tmp = E.start_local(a.bin)
    url = f"https://127.0.0.1:{E.PORT}/EWS/Exchange.asmx"
    loc = E.local_side(url)
    loc.other = E.local_other_side(url)
    results, lines = {}, []
    try:
        for s in (lab, loc, lab.other, loc.other):
            E.sweep(s)
        for s in (lab, loc):
            E.fx_meetings(s)
            o = s.other
            results[s.name] = {"meeting request": probe(o, "req", o.vars["MREQ"]), "meeting response": probe(s, "resp", s.vars["MRESP"]),
                               "meeting cancellation": probe(o, "can", o.vars["MCAN"])}
    finally:
        for s in (lab, loc, lab.other, loc.other):
            try:
                E.sweep(s)
            except Exception as e:  # noqa: BLE001
                print("sweep failed", e, file=sys.stderr)
        srv.kill()
        srv.wait(10)
        shutil.rmtree(tmp, ignore_errors=True)
    names = list(results)
    for kind in ("meeting request", "meeting response", "meeting cancellation"):
        for path in results[names[0]][kind]:
            l, m = results[names[0]][kind][path], results[names[1]][kind][path]
            lines.append(f"## {kind} / {path}: {'same' if l == m else 'DIFFERENT'}")
            if l != m:
                lines += ["   " + x for x in difflib.unified_diff(l, m, names[0], names[1], lineterm="", n=0)]
    text = "\n".join(lines)
    print(text)
    if a.save:
        with open(a.save, "w", encoding="utf-8") as f:
            f.write(text + "\n")


if __name__ == "__main__":
    main()
