#!/usr/bin/env python3
"""What the lab Exchange stores for Reply-To (PidTagReplyRecipientEntries / Names) and what it writes back as MIME.
Items are named "ZZrto..." and removed. Usage: tests/e2e/.venv/bin/python tests/live/reply_to_probe.py"""
import base64
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E  # noqa: E402
from agent_header_probe import find  # noqa: E402
from rule_forward_probe import mime_of  # noqa: E402

URI = '<t:ExtendedFieldURI PropertyTag="{}" PropertyType="{}"/>'
PROPS = [("0x004F", "Binary"), ("0x0050", "String")]


def read(a, i):
    uris = "".join(URI.format(*p) for p in PROPS)
    r = a.post(f'<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{uris}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:GetItem>')
    return re.findall(r'PropertyTag="(0x[0-9a-f]+)"[^>]*/><t:Value>([^<]*)', r.text)


def main():
    a, b = E.lab_side(), E.lab_other_side()
    cases = {"none": "", "two": f'Reply-To: "Web Form" <form@remote.test>, {b.smtp}\r\n', "same": "Reply-To: Someone <someone@remote.test>\r\n", "bare": "Reply-To: x@remote.test\r\n"}
    try:
        kept = None
        for k, h in cases.items():
            raw = f"From: Someone <someone@remote.test>\r\nTo: {a.smtp}\r\nSubject: ZZrto {k}\r\n{h}Message-ID: <{k}@remote.test>\r\nMIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nhi\r\n"
            r = a.post('<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="inbox"/></m:SavedItemFolderId><m:Items><t:Message>'
                       f'<t:MimeContent CharacterSet="UTF-8">{base64.b64encode(raw.encode()).decode()}</t:MimeContent></t:Message></m:Items></m:CreateItem>')
            i = re.search(r'ItemId Id="([^"]+)', r.text).group(1)
            got = read(a, i)
            for tag, v in got:
                print(k, tag, base64.b64decode(v).hex() if tag == "0x4f" else repr(v))
            print(k, "mime", re.findall(rb"(?mi)^reply-to:.*(?:\r\n[ \t].*)*", mime_of(a, i)))
            if k == "two":
                kept = dict(got)
        ext = "".join(f"<t:ExtendedProperty>{URI.format(*p)}<t:Value>{kept[hex(int(p[0], 16))]}</t:Value></t:ExtendedProperty>" for p in PROPS)
        r = a.post(f'<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:Subject>ZZrto client</t:Subject><t:Body BodyType="Text">x</t:Body>{ext}</t:Message></m:Items></m:CreateItem>')
        i = re.search(r'ItemId Id="([^"]+)', r.text)
        print("client", re.findall(rb"(?mi)^reply-to:.*(?:\r\n[ \t].*)*", mime_of(a, i.group(1))) if i else r.text[-500:])
    finally:
        for f in ("inbox", "drafts", "deleteditems"):
            for i, _ in find(a, f, "ZZrto"):
                a.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')
        print("left:", [s for f in ("inbox", "drafts", "deleteditems") for _, s in find(a, f, "ZZrto")])


if __name__ == "__main__":
    main()
