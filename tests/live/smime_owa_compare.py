#!/usr/bin/env python3
"""Signed and encrypted messages in Outlook on the web: the same requests to the lab Exchange and a local exmail, with and without the
S/MIME control (header X-OWA-SmimeInstalled), and what a forward (EWS) carries. The opaque-signed message is a real one (openssl).
Items are named "ZZsm..." and removed. Usage: tests/e2e/.venv/bin/python tests/live/smime_owa_compare.py [--bin target/debug/exmail]"""
import base64
import os
import re
import subprocess
import sys
import tempfile
import warnings

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as ec  # noqa: E402
import owa_compare_list as ol  # noqa: E402
from agent_header_probe import find  # noqa: E402
from smime_edit_probe import INNER, make, show  # noqa: E402
from smime_probe import OPAQUE, SIGNED  # noqa: E402


def opaque_signed():
    with tempfile.TemporaryDirectory() as d:
        run = lambda *a: subprocess.run(["openssl", *a], cwd=d, check=True, capture_output=True)
        run("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "k", "-out", "c", "-days", "2", "-subj", "/CN=ZZ")
        part = INNER.split("--sig1\r\n", 1)[1].split("\r\n--sig1\r\n", 1)[0].replace("with a file", "opaque words")
        open(os.path.join(d, "in"), "w", newline="").write(part)
        run("cms", "-sign", "-nodetach", "-binary", "-stream", "-indef", "-in", "in", "-signer", "c", "-inkey", "k", "-outform", "DER", "-out", "o")
        b = base64.encodebytes(open(os.path.join(d, "o"), "rb").read()).decode().replace("\n", "\r\n")
    return f'Content-Type: application/pkcs7-mime; smime-type=signed-data; name="smime.p7m"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename="smime.p7m"\r\n\r\n{b}'


def walk(v, key):
    if isinstance(v, dict):
        for k, x in v.items():
            if k == key:
                yield x
            yield from walk(x, key)
    elif isinstance(v, list):
        for x in v:
            yield from walk(x, key)


def text(v):
    v = v.get("Value", "") if isinstance(v, dict) else v
    return re.sub(r"\s+", " ", re.sub(r"<[^>]*>", "", str(v)).replace("&nbsp; ", " ")).strip()[:80]


def summary(js):
    atts = [(a.get("Name"), a.get("ContentType"), a.get("IsInline")) for l in walk(js, "Attachments") if isinstance(l, list) for a in l if isinstance(a, dict)]
    one = lambda k: [text(x) for x in walk(js, k)]
    return f"class={one('ItemClass')} has={one('HasAttachments')} atts={atts} body={one('Body')} norm={one('NormalizedBody')} unique={one('UniqueBody')} preview={one('Preview')}"


def side_lines(ews, owa, cases):
    out = []
    for name, part in cases.items():
        i, ck = make(ews, "o " + name, part)
        for control in (False, True):
            owa.s.headers["X-OWA-SmimeInstalled"] = "1" if control else "0"
            for shape in ("ItemNormalizedBody", "MessageDetails", "ItemPart"):
                st, js = owa.call("GetItem", {"ItemShape": ol.READ_SHAPE, "ShapeName": shape, "ItemIds": [{"__type": "ItemId:#Exchange", "Id": i}]})
                out.append(f"{name} control={control} GetItem {shape}: {st} {summary(js)}")
                if shape == "ItemNormalizedBody":
                    conv = next((c["Id"] for c in walk(js, "ConversationId") if isinstance(c, dict)), None)
                    ids = [a["AttachmentId"]["Id"] for l in walk(js, "Attachments") if isinstance(l, list) for a in l if isinstance(a, dict)]
                    for aid in ids:
                        r = owa.s.get(owa.base + "/owa/service.svc/s/GetFileAttachment", params={"id": aid, "X-OWA-CANARY": owa.canary}, timeout=60)
                        out.append(f"{name} control={control} file: {r.status_code} {r.headers.get('Content-Type')} {r.content[:24]!r}")
            if conv:
                st, js = owa.call("GetConversationItems", {"ItemShape": ol.READ_SHAPE, "ShapeName": "ItemPart", "FoldersToIgnore": [], "MaxItemsToReturn": 20, "SortOrder": "DateOrderDescending", "Conversations": [{"__type": "ConversationRequestType:#Exchange", "ConversationId": {"__type": "ItemId:#Exchange", "Id": conv}, "SyncState": ""}]})
                out.append(f"{name} control={control} GetConversationItems: {st} {summary(js)}")
        for el in ("ForwardItem", "ReplyToItem"):
            r = ews.post(f'<m:CreateItem MessageDisposition="SaveOnly"><m:Items><t:{el}><t:ReferenceItemId Id="{i}" ChangeKey="{ck}"/><t:NewBodyContent BodyType="Text">see</t:NewBodyContent></t:{el}></m:Items></m:CreateItem>').text
            n = re.search(r'ItemId Id="([^"]+)', r)
            if not n:
                out.append(f"{name} {el}: {re.findall('<m:ResponseCode>([^<]*)', r)}")
                continue
            q = ews.post(f'<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:BodyType>Text</t:BodyType><t:AdditionalProperties><t:FieldURI FieldURI="item:ItemClass"/><t:FieldURI FieldURI="item:Attachments"/><t:FieldURI FieldURI="item:Body"/></t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{n.group(1)}"/></m:ItemIds></m:GetItem>').text
            g = lambda k: re.findall(rf"<t:{k}[^>]*>([^<]*)", q)
            words = [w for w in ("signed  words", "with a file", "opaque words") if w in "".join(g("Body"))]
            out.append(f"{name} {el}: class={g('ItemClass')} atts={g('Name')} quoted={words}")
    return out


def clean(ews):
    for f in ("inbox", "drafts", "deleteditems"):
        for i, _ in find(ews, f, "ZZsm") + find(ews, f, "FW: ZZsm") + find(ews, f, "RE: ZZsm"):
            ews.post(f'<m:DeleteItem DeleteType="HardDelete"><m:ItemIds><t:ItemId Id="{i}"/></m:ItemIds></m:DeleteItem>')


def main():
    warnings.filterwarnings("ignore")
    binary = sys.argv[sys.argv.index("--bin") + 1] if "--bin" in sys.argv else os.path.join(ec.ROOT, "target", "debug", "exmail")
    cases = {"signed": SIGNED, "inner": INNER, "opaquesigned": opaque_signed(), "encrypted": OPAQUE}
    lab = ec.lab_side()
    srv, ports = ol.start_local(binary)
    loc = ec.Side("local", f"https://127.0.0.1:{ports['https']}/EWS/Exchange.asmx", ("reatest1@example.com", "Secret-1"), "reatest1@example.com")
    try:
        a = side_lines(lab, ol.Owa("lab", ol.LAB_BASE, *ol.lab_credentials()), cases)
        b = side_lines(loc, ol.Owa("local", f"https://127.0.0.1:{ports['https']}", loc.smtp, "Secret-1"), cases)
        same = 0
        for x, y in zip(a, b):
            if x == y:
                same += 1
                print("  same  " + x)
            else:
                print("  LAB   " + x + "\n  LOCAL " + y)
        print(f"{same} of {len(a)} the same ({len(b)} local)")
    finally:
        clean(lab)
        print("left on the lab:", [s for f in ("inbox", "drafts", "deleteditems") for p in ("ZZsm", "FW: ZZsm", "RE: ZZsm") for _, s in find(lab, f, p)])
        ol.stop_local(srv) if hasattr(ol, "stop_local") else srv[0].terminate() if isinstance(srv, tuple) else srv.terminate()


if __name__ == "__main__":
    main()
