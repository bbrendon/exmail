#!/usr/bin/env python3
"""Prints the InternetMessageHeaders (name: first 70 chars of value) of delivered messages on the lab and a local exmail:
a plain message, a meeting request, a meeting response and an Automatic reply (see ews_probe_unverified.py).

Usage: tests/e2e/.venv/bin/python tests/live/ews_probe_headers.py [--bin target/debug/exmail]
"""
import argparse
import os
import re
import shutil
import sys
import html

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ews_compare as E  # noqa: E402

Q = ('<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties><t:FieldURI FieldURI="item:InternetMessageHeaders"/>'
     '</t:AdditionalProperties></m:ItemShape><m:ItemIds><t:ItemId Id="{}"/></m:ItemIds></m:GetItem>')


def dump(side, label, iid):
    g = side.post(Q.format(iid))
    print(f"## {side.name} {label}")
    for m in re.finditer(r'<t:InternetMessageHeader HeaderName="([^"]*)">([^<]*)<', g.text):
        v = html.unescape(m.group(2)).replace("\n", "\\n").replace("\r", "")
        print(f"   {m.group(1)}: {v[:90]}")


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
    try:
        for s in (lab, loc, lab.other, loc.other):
            E.sweep(s)
        for s in (lab, loc):
            E.fx_meetings(s)
            o = s.other
            dump(o, "plain", o.vars["MPLAIN"])
            dump(o, "meeting request", o.vars["MREQ"])
            dump(s, "meeting response", s.vars["MRESP"])
            dump(o, "meeting cancellation", o.vars["MCAN"])
    finally:
        for s in (lab, loc, lab.other, loc.other):
            try:
                E.sweep(s)
            except Exception as e:  # noqa: BLE001
                print("sweep failed", e, file=sys.stderr)
        srv.kill()
        srv.wait(10)
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
