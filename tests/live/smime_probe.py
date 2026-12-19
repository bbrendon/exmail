#!/usr/bin/env python3
"""S/MIME on the lab Exchange: the class and the attachment a client sees for a signed or encrypted message, and the MIME
Exchange writes for one a client made (one attachment smime.p7m). The blobs are not real signatures.
Items are named "ZZsm..." and removed. Usage: tests/e2e/.venv/bin/python tests/live/smime_probe.py"""
import base64
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E  # noqa: E402
from agent_header_probe import find  # noqa: E402
from rule_forward_probe import mime_of  # noqa: E402

BLOB = base64.b64encode(bytes(range(60))).decode()
SIGNED = ('Content-Type: multipart/signed; protocol="application/x-pkcs7-signature"; micalg=SHA1; boundary="sig1"\r\n\r\nThis is a multi-part message.\r\n\r\n'
          "--sig1\r\nContent-Type: text/plain; charset=us-ascii\r\nX-Odd:   kept\r\n\r\nsigned  words \r\nline two\r\n"
          f'--sig1\r\nContent-Type: application/x-pkcs7-signature; name="smime.p7s"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename="smime.p7s"\r\n\r\n{BLOB}\r\n--sig1--\r\n')
OPAQUE = f'Content-Type: application/pkcs7-mime; smime-type=enveloped-data; name="smime.p7m"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename="smime.p7m"\r\n\r\n{BLOB}\r\n'
PROPS = [("0x1000", "String"), ("0x1013", "Binary"), ("0x0E1B", "Boolean")]


def show(a, k, i):
    uris = "".join(f'<t:ExtendedFieldURI PropertyTag="{t}" PropertyType="{p}"/>' for t, p in PROPS)
    uris += '<t:ExtendedFieldURI DistinguishedPropertySetId="InternetHeaders" PropertyName="Content-Type" PropertyType="String"/><t:FieldURI FieldURI="item:ItemClass"/><t:FieldURI FieldURI="item:Attachments"/>'
    r = a.post(f'<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{uris}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:GetItem>').text
    print(f"===== {k}: {re.findall('<t:ItemClass>([^<]*)', r)}")
    for p in re.findall(r"<t:ExtendedProperty>(.*?)</t:ExtendedProperty>", r, re.S):
        print("  prop", re.sub(r"\s+", " ", p)[:300])
    for at in re.findall(r"<t:FileAttachment>.*?</t:FileAttachment>", r, re.S):
        aid = re.search(r'AttachmentId Id="([^"]+)', at).group(1)
        print("  att", re.sub(r"<t:AttachmentId[^>]*/?>", "", at)[:500])
        g = a.post(f'<m:GetAttachment><m:AttachmentShape/><m:AttachmentIds><t:AttachmentId Id="{aid}"/></m:AttachmentIds></m:GetAttachment>').text
        c = re.search(r"<t:Content>([^<]*)", g)
        print("  content", base64.b64decode(c.group(1)) if c else g[-300:])
    print("  mime:\n" + mime_of(a, i).decode("latin1"))


def main():
    a = E.lab_side()
    try:
        for k, part in {"signed": SIGNED, "opaque": OPAQUE}.items():
            raw = f"From: Someone <someone@remote.test>\r\nTo: {a.smtp}\r\nSubject: ZZsm {k}\r\nMessage-ID: <{k}@remote.test>\r\nMIME-Version: 1.0\r\n{part}"
            r = a.post('<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="inbox"/></m:SavedItemFolderId><m:Items><t:Message>'
                       f'<t:MimeContent CharacterSet="UTF-8">{base64.b64encode(raw.encode()).decode()}</t:MimeContent></t:Message></m:Items></m:CreateItem>')
            show(a, "received " + k, re.search(r'ItemId Id="([^"]+)', r.text).group(1))
        cases = {"client signed": ("IPM.Note.SMIME.MultipartSigned", "multipart/signed", SIGNED.encode()),
                 "client opaque": ("IPM.Note.SMIME", "application/pkcs7-mime", bytes(range(60))),
                 "client notype": ("IPM.Note.SMIME", "", bytes(range(60)))}
        for k, (cls, ct, data) in cases.items():
            ctx = f"<t:ContentType>{ct}</t:ContentType>" if ct else ""
            r = a.post(f'<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:ItemClass>{cls}</t:ItemClass><t:Subject>ZZsm {k}</t:Subject><t:Body BodyType="Text">shown words</t:Body>'
                       f'<t:Attachments><t:FileAttachment><t:Name>smime.p7m</t:Name>{ctx}<t:Content>{base64.b64encode(data).decode()}</t:Content></t:FileAttachment></t:Attachments></t:Message></m:Items></m:CreateItem>')
            i = re.search(r'ItemId Id="([^"]+)', r.text)
            if i:
                show(a, k, i.group(1))
            else:
                print(k, r.text[-500:])
    finally:
        for f in ("inbox", "drafts", "deleteditems"):
            for i, _ in find(a, f, "ZZsm"):
                a.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')
        print("left:", [s for f in ("inbox", "drafts", "deleteditems") for _, s in find(a, f, "ZZsm")])


if __name__ == "__main__":
    main()
