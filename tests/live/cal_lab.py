"""Shared helpers for the calendar live comparisons against the lab Exchange (EWS over NTLM).

Only the two lab test accounts are used (reatest1, reatest2); credentials are read from
analysis/raw/lab-credentials.txt ("user@domain<TAB>password" per line) and are never printed.
"""
import os
import re
import sys
import warnings

import requests
from requests_ntlm import HttpNtlmAuth

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
EWS = os.environ.get("LAB_EWS", "https://192.0.2.104/EWS/Exchange.asmx")
warnings.filterwarnings("ignore")

NS = ('xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" '
      'xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types" '
      'xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages"')


def load_accounts():
    out = {}
    for line in open(os.path.join(ROOT, "analysis", "raw", "lab-credentials.txt"), encoding="utf-8"):
        line = line.rstrip("\r\n")
        if "\t" not in line:
            continue
        upn, pw = line.split("\t", 1)
        out[upn.split("@")[0].lower()] = (upn, pw)
    return out


class Lab:
    """One EWS session as a test account."""

    def __init__(self, short):
        accts = load_accounts()
        if short not in ("reatest1", "reatest2"):
            raise SystemExit("only the lab test accounts may be used")
        self.upn, pw = accts[short]
        self.smtp = self.upn
        self.s = requests.Session()
        self.s.verify = False
        self.s.auth = HttpNtlmAuth(self.upn, pw)

    def call(self, body, header=""):
        env = (f'<?xml version="1.0" encoding="utf-8"?><s:Envelope {NS}><s:Header>'
               f'<t:RequestServerVersionVersion/>{header}</s:Header><s:Body>{body}</s:Body></s:Envelope>')
        env = env.replace("<t:RequestServerVersionVersion/>", '<t:RequestServerVersion Version="Exchange2013_SP1"/>')
        r = self.s.post(EWS, data=env.encode(), headers={"Content-Type": "text/xml; charset=utf-8"}, timeout=60)
        if r.status_code != 200:
            m = re.search(r"<faultstring[^>]*>(.*?)</faultstring>|<(?:\w+:)?MessageText>(.*?)<", r.text, re.S)
            raise RuntimeError(f"EWS HTTP {r.status_code} {(m.group(1) or m.group(2))[:300] if m else ''}")
        return r.text


def tag(xml, name):
    """First text of <...:name>...</...:name>."""
    m = re.search(rf"<(?:\w+:)?{name}[^>]*>(.*?)</(?:\w+:)?{name}>", xml, re.S)
    return m.group(1) if m else None


def tags(xml, name):
    return re.findall(rf"<(?:\w+:)?{name}[^>]*>(.*?)</(?:\w+:)?{name}>", xml, re.S)


def ok(xml):
    codes = re.findall(r'ResponseClass="(\w+)"', xml)
    return bool(codes) and all(c == "Success" for c in codes)


def attr(xml, name, attr_name):
    m = re.search(rf'<(?:\w+:)?{name}\s[^>]*{attr_name}="([^"]*)"', xml)
    return m.group(1) if m else None


if __name__ == "__main__":
    for who in ("reatest1", "reatest2"):
        lab = Lab(who)
        x = lab.call('<m:GetFolder><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape></m:FolderShape>'
                     '<m:FolderIds><t:DistinguishedFolderId Id="calendar"/></m:FolderIds></m:GetFolder>')
        print(who, "ok" if ok(x) else "FAILED")
