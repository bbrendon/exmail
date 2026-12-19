#!/usr/bin/env python3
"""EWS on received S/MIME messages of the lab Exchange: HasAttachments (GetItem, FindItem), and what UpdateItem,
CreateAttachment and DeleteAttachment leave of the class, the attachments and the MIME. Items are named "ZZsm..." and
removed. Usage: tests/e2e/.venv/bin/python tests/live/smime_edit_probe.py"""
import base64
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E  # noqa: E402
from agent_header_probe import find  # noqa: E402
from rule_forward_probe import mime_of  # noqa: E402
from smime_probe import BLOB, OPAQUE, SIGNED  # noqa: E402

INNER = ('Content-Type: multipart/signed; protocol="application/x-pkcs7-signature"; micalg=SHA1; boundary="sig1"\r\n\r\n--sig1\r\n'
         'Content-Type: multipart/mixed; boundary="in1"\r\n\r\n--in1\r\nContent-Type: text/plain\r\n\r\nwith a file\r\n--in1\r\n'
         'Content-Type: text/plain; name="inner.txt"\r\nContent-Disposition: attachment; filename="inner.txt"\r\n\r\ninner\r\n--in1--\r\n'
         f'--sig1\r\nContent-Type: application/x-pkcs7-signature; name="smime.p7s"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename="smime.p7s"\r\n\r\n{BLOB}\r\n--sig1--\r\n')


def make(a, name, part):
    raw = f"From: Someone <someone@remote.test>\r\nTo: {a.smtp}\r\nSubject: ZZsm {name}\r\nMessage-ID: <{name.replace(' ', '')}@remote.test>\r\nMIME-Version: 1.0\r\n{part}"
    r = a.post('<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="inbox"/></m:SavedItemFolderId><m:Items><t:Message>'
               f'<t:MimeContent CharacterSet="UTF-8">{base64.b64encode(raw.encode()).decode()}</t:MimeContent>'
               # Received, not a draft (Exchange refuses a reply to a draft).
               '<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x0E07" PropertyType="Integer"/><t:Value>1</t:Value></t:ExtendedProperty></t:Message></m:Items></m:CreateItem>').text
    return re.search(r'ItemId Id="([^"]+)" ChangeKey="([^"]+)', r).groups()


def show(a, label, i, mime=True):
    f = "".join(f'<t:FieldURI FieldURI="item:{n}"/>' for n in ("ItemClass", "Subject", "HasAttachments", "Attachments", "Body"))
    r = a.post(f'<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:BodyType>Text</t:BodyType><t:AdditionalProperties>{f}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:GetItem>').text
    g = lambda n: re.findall(rf"<t:{n}[^>]*>([^<]*)", r)
    print(f"== {label}: class={g('ItemClass')} has={g('HasAttachments')} atts={list(zip(g('Name'), g('ContentType'), g('Size')))} body={g('Body')}")
    if mime:
        print("  mime:\n" + mime_of(a, i).decode("latin1"))
    return re.findall(r'AttachmentId Id="([^"]+)', r)


def code(r):
    return re.findall(r"<m:ResponseCode>([^<]*)|<m:MessageText>([^<]*)", r.text)


def main():
    a = E.lab_side()
    try:
        for name, part in {"signed": SIGNED, "inner": INNER, "opaque": OPAQUE}.items():
            i, _ = make(a, name, part)
            show(a, "received " + name, i, mime=False)
        r = a.post('<m:FindItem Traversal="Shallow"><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:Subject"/><t:FieldURI FieldURI="item:HasAttachments"/></t:AdditionalProperties></m:ItemShape>'
                   '<m:Restriction><t:Contains ContainmentMode="Prefixed" ContainmentComparison="IgnoreCase"><t:FieldURI FieldURI="item:Subject"/><t:Constant Value="ZZsm"/></t:Contains></m:Restriction><m:ParentFolderIds><t:DistinguishedFolderId Id="inbox"/></m:ParentFolderIds></m:FindItem>').text
        print("find", re.findall(r"<t:Subject>([^<]*)</t:Subject>.*?<t:HasAttachments>([^<]*)", r, re.S))
        for name, part in {"signed": SIGNED, "opaque": OPAQUE}.items():
            for what, field, value in (("subject", "Subject", "<t:Subject>ZZsm changed</t:Subject>"), ("body", "Body", '<t:Body BodyType="Text">new body</t:Body>')):
                i, ck = make(a, name + " " + what, part)
                r = a.post(f'<m:UpdateItem ConflictResolution="AlwaysOverwrite" MessageDisposition="SaveOnly"><m:ItemChanges><t:ItemChange><t:ItemId Id="{i}" ChangeKey="{ck}"/><t:Updates><t:SetItemField><t:FieldURI FieldURI="item:{field}"/><t:Message>{value}</t:Message></t:SetItemField></t:Updates></t:ItemChange></m:ItemChanges></m:UpdateItem>')
                print("update", code(r))
                show(a, f"{name}, {what} changed", i)
            i, ck = make(a, name + " add", part)
            r = a.post(f'<m:CreateAttachment><m:ParentItemId Id="{i}" ChangeKey="{ck}"/><m:Attachments><t:FileAttachment><t:Name>added.txt</t:Name><t:Content>aGk=</t:Content></t:FileAttachment></m:Attachments></m:CreateAttachment>')
            print("add", code(r))
            show(a, name + ", file added", i)
            i, ck = make(a, name + " del", part)
            ids = show(a, name + " before delete", i, mime=False)
            r = a.post(f'<m:DeleteAttachment><m:AttachmentIds><t:AttachmentId Id="{ids[0]}"/></m:AttachmentIds></m:DeleteAttachment>')
            print("delete", code(r))
            show(a, name + ", attachment deleted", i)
    finally:
        for f in ("inbox", "drafts", "deleteditems"):
            for i, _ in find(a, f, "ZZsm"):
                a.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')
        print("left:", [s for f in ("inbox", "drafts", "deleteditems") for _, s in find(a, f, "ZZsm")])


if __name__ == "__main__":
    main()
