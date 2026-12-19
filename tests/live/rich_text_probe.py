#!/usr/bin/env python3
"""What the lab Exchange makes of a Rich Text message (PidTagRtfCompressed is its only body): the HTML and text body, the
MIME of the draft, and the MIME the recipient of the same message gets. Items are named "ZZrt..." and removed again.

Usage: tests/e2e/.venv/bin/python tests/live/rich_text_probe.py <out-dir> [only: font,table,...]
"""
import base64
import os
import re
import struct
import sys
import time
from html import unescape

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E  # noqa: E402
from agent_header_probe import find  # noqa: E402
from rule_forward_probe import mime_of  # noqa: E402

TOP = (r"{\rtf1\ansi\ansicpg1252\deff0{\fonttbl{\f0\fswiss\fcharset0 Calibri;}{\f1\froman\fcharset0 Times New Roman;}{\f2\fnil\fcharset2 Symbol;}"
       r"{\f3\fswiss\fcharset238 Arial CE;}}{\colortbl ;\red255\green0\blue0;\red0\green0\blue255;\red255\green255\blue0;}" "\r\n" r"\viewkind4\uc1\pard\f0\fs22 ")
CASES = {
    "plain": r"Hello world\par Second line\par\par After an empty one\par",
    "font": r"Normal \b bold\b0  \i italic\i0  \ul under\ulnone  \strike gone\strike0  \cf1 red\cf0  \highlight3 marked\highlight0  \f1\fs36 big serif\f0\fs22  x\super 2\nosupersub  y\sub 3\nosupersub\par",
    "para": r"left\par\pard\qc centre\par\pard\qr right\par\pard\li720\fi-360\ri360 hanging\par\pard\sb240\sa120 spaced\par\pard\qj justified\line next line\tab tabbed\par",
    "list": r"\pard{\pntext\f2\'B7\tab}{\*\pn\pnlvlblt\pnf2\pnindent0{\pntxtb\'B7}}\fi-360\li720 one\par{\pntext\f2\'B7\tab}two\par\pard after\par"
            r"\pard{\pntext\f0 1.\tab}{\*\pn\pnlvlbody\pnf0\pnindent0\pnstart1\pndec{\pntxta.}}\fi-360\li720 first\par{\pntext\f0 2.\tab}second\par\pard end\par",
    "table": r"before\par\trowd\trgaph108\trleft-108\clbrdrt\brdrs\brdrw10\clbrdrl\brdrs\brdrw10\clbrdrb\brdrs\brdrw10\clbrdrr\brdrs\brdrw10\cellx2000\clcbpat3\cellx5000\pard\intbl a1\cell\b b1\b0\cell\row"
             r"\trowd\trgaph108\trleft-108\cellx2000\cellx5000\pard\intbl a2\cell b2\par more\cell\row\pard after\par",
    "link": r'See {\field{\*\fldinst{HYPERLINK "https://example.test/a?b=1&c=2"}}{\fldrslt{\ul\cf2 the page}}} now\par',
    "chars": r"caf\'e9 @8364? @26085?@26412? {\f3 \'b3\'f3d\'9f} <b> & \lquote s\rquote  \endash  a\~b  two  spaces \emdash  \bullet\par".replace("@", chr(92) + "u"),
    # What Word (Outlook's editor) writes: a list table, a picture, merged and nested cells, HTML carried in RTF.
    "wordlist": r"{\*\listtable{\list\listtemplateid1\listhybrid{\listlevel\levelnfc23\levelnfcn23\leveljc0\levelstartat1{\leveltext\'01\'b7;}{\levelnumbers;}\f2\fi-360\li720}{\listlevel\levelnfc0\levelnfcn0\levelstartat1{\leveltext\'02\'01.;}{\levelnumbers\'01;}\fi-360\li1440}\listid77}}"
                r"{\*\listoverridetable{\listoverride\listid77\listoverridecount0\ls1}}"
                r"\pard\plain\f0\fs22\ls1\ilvl0\fi-360\li720{\listtext\pard\plain\f2\'b7\tab}dot one\par{\listtext\pard\plain\f2\'b7\tab}dot two\par\pard\ls1\ilvl1\fi-360\li1440{\listtext 1.\tab}inner\par\pard after\par",
    "pict": r"pic {\pict\pngblip\picw26\pich26\picwgoal750\pichgoal450 89504e470d0a1a0a0000000d4948445200000001000000010802000000907753de0000000c4944415408d763f8cfc0000003010100c9fe92ef0000000049454e44ae426082} end\par",
    "merged": r"\trowd\clmgf\cellx2000\clmrg\cellx4000\clvmgf\cellx6000\pard\intbl wide\cell\cell tall\cell\row\trowd\cellx2000\cellx4000\clvmrg\cellx6000\pard\intbl\qc a\cell\pard\intbl b\cell\cell\row\pard after\par",
    "nested": r"\trowd\cellx3000\cellx6000\pard\intbl out\par\pard\intbl\itap2 in1\nestcell in2\nestcell{\*\nesttableprops\trowd\cellx1000\cellx2000\nestrow}{\nonesttables\par}\pard\intbl tail\cell right\cell\row\pard after\par",
    "fromhtml": r"}{\rtf1\ansi\ansicpg1252\fromhtml1 \deff0{\fonttbl{\f0\fswiss Arial;}}{\*\htmltag19 <html>}{\*\htmltag50 <body>}{\*\htmltag64 <p>}\htmlrtf {\htmlrtf0 Hi {\*\htmltag84 <b>}\htmlrtf {\b\htmlrtf0 there{\*\htmltag92 </b>}\htmlrtf }\htmlrtf0{\*\htmltag72 </p>}\htmlrtf\par}\htmlrtf0{\*\htmltag58 </body>}{\*\htmltag27 </html>}",
    "caps": r"\caps caps\caps0  \scaps small\scaps0  \v hidden\v0 shown {\b a}{\b b}\i c\plain  plain again\par\pard\fs20   lead\par\page x\~\par{\header head}{\footnote foot} z\par",
    # Outlook's synchronization log: the first entry of the color table is spelled out.
    "log": r"}{\rtf1\ansi\deff0{\fonttbl{\f0\froman\fcharset0\fprq2 Arial;}{\f1\fswiss\fprq2\fcharset0 Arial;}}{\colortbl\red0\green0\blue0;\red128\green0\blue0;}\plain\fs18" "\r\n"
           r"\uc1 22:36:13 Synchronizer Version 16.0\par" "\r\n" r"22:36:13 Synchronizing Mailbox '\f1 Alice\f0 '\par" "\r\n" r"22:36:13 \cf1 Done\cf0\par" "\r\n",
    "color0": r"}{\rtf1\ansi\deff0{\fonttbl{\f0 Arial;}}{\colortbl\red0\green128\blue0;\red0\green0\blue0;\red255\green0\blue0;}\fs20 none \cf0 zero\cf1  one\cf2  two \cf0\highlight0 hl0 \highlight1 hl1 \highlight0 end\par",
    "nested2": r"\trowd\cellx3000\cellx6000\pard\intbl out\par\pard\intbl\itap2 in1\nestcell in2\nestcell{\*\nesttableprops\trowd\cellx1000\cellx2000\nestrow}{\nonesttables\par}\pard\intbl tail\cell right\cell\trowd\cellx3000\cellx6000\row\pard after\par",
    "attach": r"above \objattph\'20 below\par",
}


def compressed(rtf):
    """PidTagRtfCompressed in its uncompressed form (MS-OXRTFCP, COMPTYPE "MELA")."""
    raw = rtf.encode("ascii")
    return struct.pack("<IIII", len(raw) + 12, len(raw), 0x414C454D, 0) + raw


def main():
    out = sys.argv[1]
    only = set(sys.argv[2].split(",")) if len(sys.argv) > 2 else None
    os.makedirs(out, exist_ok=True)
    a, b = E.lab_side(), E.lab_other_side()
    t = str(int(time.time()))
    jobs = [k for k in CASES if not only or k in only]
    get = lambda x, i, kind: re.search(r"<t:Body BodyType[^>]*?(?:/>|>(.*?)</t:Body>)", x.post(
        f'<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:BodyType>{kind}</t:BodyType><t:AdditionalProperties><t:FieldURI FieldURI="item:Body"/></t:AdditionalProperties></m:ItemShape>'
        f'<m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:GetItem>').text, re.S)
    try:
        for k in jobs:
            rtf = TOP + CASES[k] + "}" if not CASES[k].startswith("}") else CASES[k][1:] + "}"
            open(f"{out}/{k}.rtf", "w", newline="").write(rtf)
            att = "<t:Attachments><t:FileAttachment><t:Name>note.txt</t:Name><t:Content>aGk=</t:Content></t:FileAttachment></t:Attachments>" if k == "attach" else ""
            r = b.post(f'<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:Message><t:Subject>ZZrt {t} {k}</t:Subject>{att}<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag="0x1009" PropertyType="Binary"/>'
                       f'<t:Value>{base64.b64encode(compressed(rtf)).decode()}</t:Value></t:ExtendedProperty><t:ToRecipients><t:Mailbox><t:EmailAddress>{a.smtp}</t:EmailAddress></t:Mailbox></t:ToRecipients>'
                       "</t:Message></m:Items></m:CreateItem>")
            m = re.search(r'ItemId Id="([^"]+)" ChangeKey="([^"]+)', r.text)
            print(k, re.findall(r"(?:ResponseCode|MessageText)>([^<]*)", r.text))
            if not m:
                continue
            i = m.group(1)
            for kind, ext in (("HTML", "html"), ("Text", "txt")):
                g = get(b, i, kind)
                open(f"{out}/{k}.{ext}", "w", newline="").write(unescape((g.group(1) if g else None) or ""))
            open(f"{out}/{k}.draft.eml", "wb").write(mime_of(b, i))
            # The change key of now: adding an attachment changes it.
            ck = re.search(r'ChangeKey="([^"]+)', b.post(f'<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape></m:ItemShape><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:GetItem>').text).group(1)
            r = b.post(f'<m:SendItem SaveItemToFolder="false"><m:ItemIds><t:ItemId Id="{i}" ChangeKey="{ck}"/></m:ItemIds></m:SendItem>')
            print("  send", re.findall(r"ResponseCode>([^<]*)", r.text))
            time.sleep(13)  # the lab's submission rate
        got = set()
        for _ in range(20):
            for k in jobs:
                if k not in got and (hit := find(a, "inbox", f"ZZrt {t} {k}")):
                    open(f"{out}/{k}.received.eml", "wb").write(mime_of(a, hit[0][0]))
                    got.add(k)
            if len(got) == len(jobs):
                break
            time.sleep(3)
        print("arrived", len(got), "missing", sorted(set(jobs) - got))
    finally:
        for x in (a, b):
            for f in ("inbox", "sentitems", "drafts", "deleteditems"):
                for i, _ in find(x, f, f"ZZrt {t}"):
                    x.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')
        print("left:", [s for x in (a, b) for f in ("inbox", "sentitems", "drafts", "deleteditems") for _, s in find(x, f, f"ZZrt {t}")])


if __name__ == "__main__":
    main()
