"""What the lab Exchange answers for InternetMessageHeaders: address headers, encoded words, parameters, order.
The item is named "ZZqh..." and removed. Usage: tests/e2e/.venv/bin/python tests/live/internet_headers_probe.py"""
import base64
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E
from agent_header_probe import find
a=E.lab_side()
q='"=?utf-8?Q?caf=C3=A9?=" <c@remote.test>'
names=['From','To','Cc','Bcc','Sender','Reply-To','Resent-From','Resent-To','Resent-Cc','Resent-Bcc','Resent-Sender','Resent-Reply-To','Disposition-Notification-To','Return-Receipt-To','Errors-To','Return-Path','Approved','X-From','Apparently-To']
raw=''.join(f'{n}: {q}\r\n' for n in names)+'Subject: =?utf-8?Q?ZZqh_caf=C3=A9?=\r\nThread-Topic: =?utf-8?Q?caf=C3=A9?=\r\nX-Text: =?utf-8?Q?caf=C3=A9?= "=?utf-8?Q?caf=C3=A9?="\r\nX-Empty:\r\nx-text: two\r\nDate: 23 Dec 2026 14:46:40 +0000\r\nContent-Disposition: inline; filename=a\r\nContent-Type: text/plain; charset=utf-8\r\nMIME-Version: 1.0\r\n\r\nhi\r\n'
try:
    r=a.post('<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="inbox"/></m:SavedItemFolderId><m:Items><t:Message><t:MimeContent CharacterSet="UTF-8">'+base64.b64encode(raw.encode()).decode()+'</t:MimeContent></t:Message></m:Items></m:CreateItem>')
    i=re.search(r'ItemId Id="([^"]+)',r.text).group(1)
    for u in ['<t:FieldURI FieldURI="item:InternetMessageHeaders"/>','<t:IndexedFieldURI FieldURI="item:InternetMessageHeader" FieldIndex="From"/><t:IndexedFieldURI FieldURI="item:InternetMessageHeader" FieldIndex="X-Text"/>']:
        r=a.post(f'<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>{u}</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:GetItem>'); r.encoding='utf-8'
        for h in re.findall(r'HeaderName="([^"]+)">([^<]*)',r.text): print(h)
        print('--')
finally:
    for i,_ in find(a,'inbox','ZZqh'): a.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')
