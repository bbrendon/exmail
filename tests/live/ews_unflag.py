#!/usr/bin/env python3
"""Flagging and unflagging a message through its properties (as Apple Mail does), on the lab and on a local exmail.

Usage: tests/e2e/.venv/bin/python tests/live/ews_unflag.py target/debug/exmail
Creates one message "ZZUnflag" in Drafts of the test account and deletes it again.
"""
import os, re, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E

COMMON = "00062008-0000-0000-C000-000000000046"
URI = {"1090": '<t:ExtendedFieldURI PropertyTag="0x1090" PropertyType="Integer"/>',
       "1095": '<t:ExtendedFieldURI PropertyTag="0x1095" PropertyType="Integer"/>',
       "0e2b": '<t:ExtendedFieldURI PropertyTag="0x0E2B" PropertyType="Integer"/>',
       "request": f'<t:ExtendedFieldURI PropertySetId="{COMMON}" PropertyId="34096" PropertyType="String"/>'}


def run(s):
    out = {}
    t = s.post('<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:Subject>ZZUnflag</t:Subject></t:Message></m:Items></m:CreateItem>').text
    i = re.search(r'<t:ItemId Id="([^"]+)"', t)[1]

    def update(name, *changes):
        x = ""
        for k, v in changes:
            x += (f"<t:DeleteItemField>{URI[k]}</t:DeleteItemField>" if v is None else
                  f"<t:SetItemField>{URI[k]}<t:Message><t:ExtendedProperty>{URI[k]}<t:Value>{v}</t:Value></t:ExtendedProperty></t:Message></t:SetItemField>")
        t = s.post('<m:UpdateItem MessageDisposition="SaveOnly" ConflictResolution="AlwaysOverwrite"><m:ItemChanges><t:ItemChange>'
                   f'<t:ItemId Id="{i}"/><t:Updates>{x}</t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>', version="Exchange2007_SP1").text
        code = re.findall(r"<m:ResponseCode>([^<]*)", t)
        g = s.post('<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Flag"/>'
                   + "".join(URI.values()) + f'</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:GetItem>').text
        out[name] = (code, re.findall(r"<t:FlagStatus>([^<]*)", g), re.findall(r'(?:PropertyTag|PropertyId)="([^"]*)"[^>]*/><t:Value>([^<]*)', g))
    try:
        update("flag", ("1090", 2), ("1095", 6), ("request", "Follow up"))
        update("unflag, all", ("1090", None), ("1095", None), ("request", None))
        update("flag again", ("1090", 2), ("1095", 6), ("request", "Follow up"))
        update("unflag, status only", ("1090", None))
        update("delete what is not there", ("1090", None))
        update("status 0", ("1090", 0))
    finally:
        s.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')
    return out


if __name__ == "__main__":
    srv, tmp = E.start_local(sys.argv[1])
    try:
        lab, local = run(E.lab_side()), run(E.local_side(f"https://127.0.0.1:{E.PORT}/EWS/Exchange.asmx"))
    finally:
        srv.terminate()
        srv.wait()
    for k in lab:
        print("same" if lab[k] == local[k] else "DIFF", k, "\n    lab  ", lab[k], *([] if lab[k] == local[k] else ["\n    local", local[k]]))
