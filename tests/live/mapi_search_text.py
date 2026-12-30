#!/usr/bin/env python3
"""Search folders on the full-text properties (what Outlook's "Find more on the server" sets) on the lab Exchange and on exmail:
which messages does each restriction find?  Usage: tests/e2e/.venv/bin/python tests/live/mapi_search_text.py --local BIN
Creates two messages and one search folder on both sides and deletes them again. Exit status 0: no difference.
Known (2026-12-29): the lab compares the class and the categories by words too when it searches its index: a part inside a
word is not found, one word of a category is. No client request depends on it.
The lab password is read from analysis/raw/lab-credentials.txt and never printed."""
import argparse
import os
import struct
import sys
import time
import uuid

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as ews  # noqa: E402
import mapi_diff  # noqa: E402
from mapi_wire import *  # noqa: E402,F401,F403

SUB, PREFIX = 1 | 1 << 16, 2 | 1 << 16


def text(level, prop, value):
    return r_content(level, prop << 16 | 0x1F, value)


def cases(t, keywords):
    # What Outlook sends for `category:="..."`: one text against a property with several values.
    def category(level, value):
        return b"\x03" + p32(level) + p32(keywords << 16 | 0x101F) + p32(keywords << 16 | 0x001F) + value.encode("utf-16-le") + b"\0\0"

    red = f"{t}red"
    # `And` with these classes is what Outlook adds (it sends level 3, prefix and substring).
    classes = [(f"class, level {n:X}", r_and(text(SUB, 0x0EAF, f"{t}needle"), r_content(n | 1 << 16, 0x001A001F, value))) for value in ("IPM.Note", "PM.Not") for n in (0, 1, 2, 3, 0x12, 0x13, 0x23, 4)]
    return [
        *[(f"{name}, {i // 8}", r) for i, (name, r) in enumerate(classes)],
        *[(f"category {name} level {level:X}", r_count(0xFFFFFFFF, category(level, v))) for name, v in [("full", f"{red} category"), ("other case", f"{red.upper()} CATEGORY"), ("first word", red), ("second word", "category"), ("cut", f"{red} cat")] for level in (0x10000, 0x10001, 0x10002, 0)],
        ("category, no count", category(0x10000, f"{red} category")), ("category, no count, first word", category(0x10000, red)),
        ("all, word", text(SUB, 0x0EAF, f"{t}needle")), ("all, start of a word", text(SUB, 0x0EAF, f"{t}nee")), ("all, middle of a word", text(SUB, 0x0EAF, f"{t[2:]}needle")),
        ("all, whole word only", text(1 << 16, 0x0EAF, f"{t}nee")), ("all, two words", text(SUB, 0x0EAF, f"{t}needle quarterly")),
        ("all, two words, first cut", text(SUB, 0x0EAF, f"{t}nee quarterly")), ("all, phrase", text(0x20 | 1 << 16, 0x0EAF, f"{t}needle numbers")),
        ("all, phrase turned round", text(0x20 | 1 << 16, 0x0EAF, f"numbers {t}needle")), ("all, no level, two words", text(1 << 16, 0x0EAF, f"{t}needle numbers")), ("all, no level, turned round", text(1 << 16, 0x0EAF, f"numbers {t}needle")),
        ("all, phrase and substring, turned round", text(0x21 | 1 << 16, 0x0EAF, f"numb {t}nee")),
        ("all, phrase and substring, last cut", text(0x21 | 1 << 16, 0x0EAF, f"{t}needle numb")), ("all, phrase and substring, first cut", text(0x21 | 1 << 16, 0x0EAF, f"{t}nee numbers")), ("all, prefix level", text(PREFIX, 0x0EAF, f"{t}nee")),
        ("all, category", text(SUB, 0x0EAF, f"{t}red")), ("subject", text(SUB, 0x0EAC, f"{t}budget")), ("body", text(SUB, 0x0EAD, f"{t}budget")),
        ("cc", text(SUB, 0x0EB3, f"{t}dan")), ("to has no cc", text(SUB, 0x0EB2, f"{t}dan")), ("recipients", text(SUB, 0x0EB1, f"{t}dan")),
        ("all, phrase and substring, one word", text(0x21 | 1 << 16, 0x0EAF, f"{t}nee")), ("count -1 (Outlook)", r_count(0xFFFFFFFF, text(SUB, 0x0EAF, f"{t}needle"))), ("count 1", r_count(1, text(SUB, 0x0EAF, f"{t}needle"))),
    ]


PS_PUBLIC_STRINGS = uuid.UUID("00020329-0000-0000-c000-000000000046").bytes_le


def named_id(s, name):
    n = name.encode("utf-16-le") + b"\0\0"
    o = s.c.execute(b"\x56\0\0\x02" + p16(1) + b"\x01" + PS_PUBLIC_STRINGS + bytes([len(n)]) + n)
    return struct.unpack_from("<H", o, 8)[0]


def r_count(n, r):
    return b"\x0b" + p32(n) + r


def cap(target, post, t, n=270):
    """Which messages stay when more than the limit match? Created 0..n-1, received the other way round."""
    out, made = {}, []
    tag = '<t:ExtendedFieldURI PropertyTag="0x0E06" PropertyType="SystemTime"/>'
    for start in range(0, n, 90):
        x = "".join(f'<t:Message><t:ItemClass>IPM.Note</t:ItemClass><t:Subject>{i:03}</t:Subject><t:Body BodyType="Text">{t}many</t:Body><t:ExtendedProperty>{tag}'
                    f"<t:Value>2024-{12 - i // 28:02}-{28 - i % 28:02}T10:00:00Z</t:Value></t:ExtendedProperty></t:Message>" for i in range(start, min(start + 90, n)))
        made += ews.re.findall(r'ItemId Id="([^"]+)"', post(f'<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="drafts"/></m:SavedItemFolderId><m:Items>{x}</m:Items></m:CreateItem>').text)
    c = target.client()
    s = mapi_diff.Sess(c, target.essdn)
    root, _ = s.open_folder(s.root)
    fids = []
    try:
        time.sleep(8 if target.name == "lab" else 0)
        plain = text(SUB, 0x0EAF, f"{t}many")
        for name, restriction in [("no count", plain), ("count -1", r_count(0xFFFFFFFF, plain)), ("count 0", r_count(0, plain)), ("count 100", r_count(100, plain)), ("count 260", r_count(260, plain)), ("count 5000", r_count(5000, plain))]:
            sf = s.slot()
            info = s.run(rop_create_search_folder(root, sf, f"zz-cap-{t}-{len(fids)}", "", 0)).create_folder()[1]
            fids.append(info["fid"])
            s.run(rop_set_search_criteria(sf, restriction, [s.ipm], 0x26))
            time.sleep(1.5 if target.name == "lab" else 0)
            table = s.slot()
            s.run(rop_get_contents(sf, table))
            s.run(rop_set_columns(table, [0x0037001F]))
            got = []
            while True:
                rows = s.run(rop_query_rows(table, 200)).query_rows([0x0037001F])[1]
                rows = rows["rows"] if rows else []
                if not rows:
                    break
                got += [int(row[0][1]) for row in rows]
            s.free(table)
            s.free(sf)
            out[name] = f"{len(got)} found, {min(got, default=0)}..{max(got, default=0)}"
    finally:
        for f in fids:
            s.run(rop_delete_folder(root, f, 0x5)).delete_folder()
        c.disconnect()
        for start in range(0, len(made), 90):
            post('<m:DeleteItem DeleteType="HardDelete"><m:ItemIds>' + "".join(f'<t:ItemId Id="{i}"/>' for i in made[start:start + 90]) + "</m:ItemIds></m:DeleteItem>")
    return out


def run(target, post, t):
    x = ""
    for subject, body, cc, cat in [(f"quarterly {t}budget", f"the {t}needle numbers", f"{t}dan@example.org", f"{t}red category"), ("other", f"{t}budget of {t}needles", f"{t}eve@example.org", "")]:
        cats = f"<t:Categories><t:String>{cat}</t:String></t:Categories>" if cat else ""
        x += (f'<t:Message><t:ItemClass>IPM.Note</t:ItemClass><t:Subject>{subject}</t:Subject>{cats}<t:Body BodyType="Text">{body}</t:Body>'
              f"<t:CcRecipients><t:Mailbox><t:EmailAddress>{cc}</t:EmailAddress></t:Mailbox></t:CcRecipients></t:Message>")
    made = ews.re.findall(r'ItemId Id="([^"]+)"', post(f'<m:CreateItem MessageDisposition="SaveOnly"><m:SavedItemFolderId><t:DistinguishedFolderId Id="drafts"/></m:SavedItemFolderId><m:Items>{x}</m:Items></m:CreateItem>').text)
    out = {}
    c = target.client()
    s = mapi_diff.Sess(c, target.essdn)
    fids = []
    root, _ = s.open_folder(s.root)
    keywords = named_id(s, "Keywords")
    try:
        for name, restriction in cases(t, keywords):
            sf = s.slot()
            code, info = s.run(rop_create_search_folder(root, sf, f"zz-text-{t}-{len(out)}", "", 0)).create_folder()
            if code:
                out[name] = ec_name(code)
                continue
            fids.append(info["fid"])
            note = r_and(restriction, r_or(r_content(PREFIX, 0x001A001F, "IPM.Task"), r_content(PREFIX, 0x001A001F, "IPM.Note")))
            code = s.run(rop_set_search_criteria(sf, note, [s.ipm], 0x26)).skip_status(0x30)
            out[name] = (info["fid"], ec_name(code))
            s.free(sf)
        time.sleep(4 if target.name == "lab" else 0)
        for name, v in list(out.items()):
            if isinstance(v, tuple):
                # The number of rows is the number of messages found.
                sf, _ = s.open_folder(v[0])
                table = s.slot()
                code, rows = s.run(rop_get_contents(sf, table)).table_count(0x05)
                s.free(table)
                s.free(sf)
                out[name] = f"{v[1]}, {rows if not code else ec_name(code)} found"
    finally:
        for f in fids:
            s.run(rop_delete_folder(root, f, 0x5)).delete_folder()
        c.disconnect()
        post('<m:DeleteItem DeleteType="HardDelete"><m:ItemIds>' + "".join(f'<t:ItemId Id="{i}"/>' for i in made) + "</m:ItemIds></m:DeleteItem>")
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--local", required=True)
    ap.add_argument("--cap", action="store_true", help="the limit on the number of hits (270 messages) instead")
    a = ap.parse_args()
    t = "zq" + uuid.uuid4().hex[:6]
    lab_side = ews.lab_side()
    lab_target = next(x for x in map(mapi_diff.lab_target, range(9)) if x.user == lab_side.smtp)
    do = cap if a.cap else run
    lab = do(lab_target, lab_side.post, t)
    if a.cap:
        print(lab, flush=True)
    with mapi_diff.LocalServer(a.local) as target:
        target.autodiscover()
        local = do(target, lambda b: ews.requests.post(target.base + "/EWS/Exchange.asmx", data=ews.envelope(b).encode(), auth=(target.user, target.pw), verify=False, headers={"Content-Type": "text/xml; charset=utf-8"}), t)
    bad = [n for n in lab if lab[n] != local.get(n)]
    for n in lab:
        print(("DIFF " if n in bad else "same ") + f"{n}: lab {lab[n]} | exmail {local.get(n)}")
    return bool(bad)


if __name__ == "__main__":
    sys.exit(main())
