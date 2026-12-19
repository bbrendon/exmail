#!/usr/bin/env python3
"""Lab probe of the EWS items that ews_compare.py leaves out (EnhancedLocation, StoreEntryId, ConversationId bytes,
meeting-message InternetMessageHeaders, OOF auto-reply, add-in operation shapes): same requests to the lab and a local
exmail, printing both answers side by side (summaries, no mailbox content beyond ZZ test data). Cleans up its ZZ items.

Usage: tests/e2e/.venv/bin/python tests/live/ews_probe_unverified.py [--bin target/debug/exmail]
"""
import argparse
import base64
import os
import re
import shutil
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E  # noqa: E402


def hexs(b64):
    try:
        return base64.b64decode(b64).hex()
    except Exception:  # noqa: BLE001
        return "?" + b64


def find(rx, text, n=1):
    m = re.search(rx, text, re.S)
    return m.group(n) if m else None


def lenhex(b64):
    return (len(base64.b64decode(b64)), hexs(b64)) if b64 else None


def probe(side, out):
    p = side.post

    def say(k, v):
        out.setdefault(k, {})[side.name] = v
    r = p('<m:CreateItem SendMeetingInvitations="SendToNone"><m:Items><t:CalendarItem><t:Subject>ZZ probe loc</t:Subject><t:Start>2031-05-04T10:00:00Z</t:Start><t:End>2031-05-04T10:30:00Z</t:End>'
          '<t:Location>Room Q</t:Location><t:EnhancedLocation><t:DisplayName>Room Q</t:DisplayName><t:Annotation>note</t:Annotation>'
          '<t:PostalAddress><t:LocationSource>None</t:LocationSource></t:PostalAddress></t:EnhancedLocation></t:CalendarItem></m:Items></m:CreateItem>')
    say("CreateItem EnhancedLocation response", "NoError" if "NoError" in r.text else re.sub(r'Id="[^"]*"|ChangeKey="[^"]*"', "", r.text)[-500:])
    cal = find(r'<t:ItemId Id="([^"]+)"', r.text)
    if cal:
        g = p('<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="calendar:EnhancedLocation"/><t:FieldURI FieldURI="calendar:Location"/>'
              '<t:FieldURI FieldURI="item:StoreEntryId"/><t:FieldURI FieldURI="item:ConversationId"/></t:AdditionalProperties></m:ItemShape>'
              f'<m:ItemIds><t:ItemId Id="{cal}"/></m:ItemIds></m:GetItem>')
        say("cal EnhancedLocation", find(r"(<t:EnhancedLocation>.*?</t:EnhancedLocation>)", g.text))
        say("cal Location", find(r"<t:Location>([^<]*)", g.text))
        say("cal StoreEntryId len/hex", lenhex(find(r"<t:StoreEntryId>([^<]*)", g.text)))
        say("cal ConversationId len/hex", lenhex(find(r'<t:ConversationId Id="([^"]*)"', g.text)))
    r = p('<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:Subject>ZZ probe msg</t:Subject><t:Body BodyType="Text">x</t:Body></t:Message></m:Items></m:CreateItem>')
    mid = find(r'<t:ItemId Id="([^"]+)"', r.text)
    g = p('<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:StoreEntryId"/><t:FieldURI FieldURI="item:ConversationId"/>'
          '<t:FieldURI FieldURI="message:ConversationIndex"/></t:AdditionalProperties></m:ItemShape>'
          f'<m:ItemIds><t:ItemId Id="{mid}"/></m:ItemIds></m:GetItem>')
    say("msg StoreEntryId len/hex", lenhex(find(r"<t:StoreEntryId>([^<]*)", g.text)))
    say("msg ConversationId len/hex", lenhex(find(r'<t:ConversationId Id="([^"]*)"', g.text)))
    say("msg ConversationIndex len/hex", lenhex(find(r"<t:ConversationIndex>([^<]*)", g.text)))
    for nm, body in (("GetAppManifests", "<m:GetAppManifests/>"),
                     ("GetAppManifests 1.1", '<m:GetAppManifests><m:ApiVersionSupported>1.1</m:ApiVersionSupported><m:SchemaVersionSupported>1.1</m:SchemaVersionSupported></m:GetAppManifests>'),
                     ("GetClientExtension", "<m:GetClientExtension/>"),
                     ("GetClientExtension user", '<m:GetClientExtension IsUserScope="true"/>'),
                     ("GetClientExtension ids", '<m:GetClientExtension><m:ClientExtensionRequestedIds><t:String>nosuchid</t:String></m:ClientExtensionRequestedIds></m:GetClientExtension>')):
        r = p(body, version="Exchange2013")
        say(nm, [f"{a} = {b[:90]}" for a, b in E.norm_tree(r.content, side.name)][:30])


def mtg(side, out):
    E.fx_meetings(side)
    o = side.other
    q = '<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:InternetMessageHeaders"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{}"/></m:ItemIds></m:GetItem>'
    for key, nm in (("MREQ", "request"), ("MCAN", "cancellation")):
        iid = o.vars.get(key)
        if iid:
            g = o.post(q.format(iid))
            out.setdefault(f"meeting {nm} header names (attendee)", {})[side.name] = re.findall(r'<t:InternetMessageHeader HeaderName="([^"]*)"', g.text)
    rid = side.vars.get("MRESP")
    if rid:
        g = side.post(q.format(rid))
        out.setdefault("meeting response header names (organizer)", {})[side.name] = re.findall(r'<t:InternetMessageHeader HeaderName="([^"]*)"', g.text)


def oof(a, b, out):
    saved = b.post(E.OOF_REQ.format(b.smtp)).text
    try:
        b.post(f'<m:SetUserOofSettingsRequest><t:Mailbox><t:Address>{b.smtp}</t:Address></t:Mailbox><t:UserOofSettings><t:OofState>Enabled</t:OofState><t:ExternalAudience>All</t:ExternalAudience>'
               '<t:InternalReply><t:Message>ZZ oof internal</t:Message></t:InternalReply><t:ExternalReply><t:Message>ZZ oof external</t:Message></t:ExternalReply></t:UserOofSettings></m:SetUserOofSettingsRequest>')
        a.post('<m:CreateItem MessageDisposition="SendAndSaveCopy"><m:Items><t:Message><t:Subject>ZZ oof trigger</t:Subject><t:Body BodyType="Text">hi</t:Body><t:ToRecipients><t:Mailbox>'
               f'<t:EmailAddress>{b.smtp}</t:EmailAddress></t:Mailbox></t:ToRecipients></t:Message></m:Items></m:CreateItem>')
        rows = None
        for cls in ("IPM.Note.Rules.OofTemplate.Microsoft", "IPM.Note"):
            iid = E.wait_inbox(a, "Automatic reply: ZZ oof trigger", cls, tries=12 if cls != "IPM.Note" else 2)
            if iid:
                g = a.post('<m:GetItem><m:ItemShape><t:BaseShape>Default</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:InternetMessageHeaders"/></t:AdditionalProperties></m:ItemShape>'
                           f'<m:ItemIds><t:ItemId Id="{iid}"/></m:ItemIds></m:GetItem>')
                rows = {"class": find(r"<t:ItemClass>([^<]*)", g.text), "subject": find(r"<t:Subject>([^<]*)", g.text),
                        "headers": re.findall(r'HeaderName="([^"]*)"', g.text)}
                break
        out.setdefault("OOF auto-reply to EWS-sent mail", {})[a.name] = rows
    finally:
        E.restore_oof(b, saved)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=os.path.join(E.ROOT, "target", "debug", "exmail"))
    a = ap.parse_args()
    lab = E.lab_side()
    lab.other = E.lab_other_side()
    srv, tmp = E.start_local(a.bin)
    url = f"https://127.0.0.1:{E.PORT}/EWS/Exchange.asmx"
    loc = E.local_side(url)
    loc.other = E.local_other_side(url)
    out = {}
    try:
        for s in (lab, loc, lab.other, loc.other):
            E.sweep(s)
        for s in (lab, loc):
            probe(s, out)
        for s in (lab, loc):
            mtg(s, out)
        for s in (lab, loc):
            oof(s, s.other, out)
    finally:
        for s in (lab, loc, lab.other, loc.other):
            try:
                E.sweep(s)
            except Exception as e:  # noqa: BLE001
                print("sweep failed", e, file=sys.stderr)
        srv.kill()
        srv.wait(10)
        shutil.rmtree(tmp, ignore_errors=True)
    for k, v in out.items():
        print("##", k)
        for n, x in v.items():
            if isinstance(x, list) and x and isinstance(x[0], str) and " = " in x[0]:
                print("  ", n, ":")
                for line in x:
                    print("      ", line)
            else:
                print("  ", n, ":", x)


if __name__ == "__main__":
    main()
