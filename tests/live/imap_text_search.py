#!/usr/bin/env python3
"""Which messages do IMAP SEARCH TEXT / BODY / TO reach in a folder of more than 250 messages?

Creates a scratch folder `ZZtextsearch-<pid>` with N (default 260) messages via APPEND, runs the same searches on
the lab Exchange and on a private exmail, prints the hit sets as ranges and removes the folder again.  Test accounts
only; the password is read from analysis/raw/lab-credentials.txt and never printed.

Message i (1..N, appended in this order, so sequence number i):
  Subject "ZZ text search i", To reatest2, header X-ZZ-Tag: zzhdr<i % 2>, body "zzneedle message i zzid<i>x"
  (messages 1..5, or --rare-from K..K+4, also "zzrare"; odd messages "zzmix" in the body, even ones in a header
  X-ZZ-Mix), INTERNALDATE N-i+1 days before now (sequence order is
  arrival order; --reverse-arrival: i days, message 1 arrived last),
  Date: header (i*37 mod N) minutes after a fixed time (a permutation, so the
  newest sent messages are spread over the folder).
So a slice by sequence/arrival and a slice by sent time are told apart.

    tests/e2e/.venv/bin/python tests/live/imap_text_search.py --spawn target/debug/exmail [--n 260] [--lab-only|--exmail-only]
"""
import argparse
import imaplib
import os
import shutil
import ssl
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timedelta, timezone

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
TLS = ssl.create_default_context()
TLS.check_hostname = False
TLS.verify_mode = ssl.CERT_NONE
USER = "reatest1@contoso.com"
OPT = argparse.Namespace(reverse_arrival=False, rare_from=1)
QUERIES = [
    "ALL",
    "SUBJECT \"ZZ text search\"",
    "TEXT zzneedle",
    "BODY zzneedle",
    "TEXT zzhdr",
    "TEXT zzmix",
    "BODY zzmix",
    "TEXT zzhdr1",
    "BODY zzhdr1",
    "TEXT zzrare",
    "BODY zzrare",
    "TO reatest2",
    "NOT TEXT zzneedle",
    "NOT BODY zzneedle",
    "TEXT zzneedle SUBJECT \"ZZ text search\"",
    "BODY zzneedle SUBJECT \"ZZ text search 3\"",
    "TEXT zzneedle SUBJECT \"ZZ text search 3\"",
    "TEXT zzneedle SENTSINCE 1-Jan-2026",
    "OR TEXT zzrare SUBJECT \"ZZ text search 200\"",
    "UID TEXT zzneedle",
    "UID BODY zzneedle",
]


def ranges(nums):
    out, start, prev = [], None, None
    for n in nums:
        if start is None:
            start = prev = n
        elif n == prev + 1:
            prev = n
        else:
            out.append(f"{start}-{prev}" if start != prev else str(start))
            start = prev = n
    if start is not None:
        out.append(f"{start}-{prev}" if start != prev else str(start))
    return ",".join(out)


def message(i, n):
    date = (datetime(2026, 1, 1, 8, 0, tzinfo=timezone.utc) + timedelta(minutes=(i * 37) % n)).strftime("%a, %d %b %Y %H:%M:%S +0000")
    rare = " zzrare" if OPT.rare_from <= i < OPT.rare_from + 5 else ""
    # zzmix: in the body of odd messages, only in a header of even ones.
    mix_body, mix_hdr = (" zzmix", "") if i % 2 else ("", "X-ZZ-Mix: zzmix\r\n")
    return (f"From: REA Test 1 <reatest1@contoso.com>\r\nTo: reatest2@contoso.com\r\nSubject: ZZ text search {i}\r\n"
            f"Date: {date}\r\nMessage-ID: <zz-text-{i}-{os.getpid()}@contoso.com>\r\nX-ZZ-Tag: zzhdr{i % 2}\r\n{mix_hdr}"
            f"MIME-Version: 1.0\r\nContent-Type: text/plain; charset=us-ascii\r\n\r\nzzneedle message {i} zzid{i}x{rare}{mix_body}\r\n").encode()


def run(label, host, port, user, password, n, wait):
    folder = f"ZZtextsearch-{os.getpid()}"
    m = imaplib.IMAP4_SSL(host, port, ssl_context=TLS, timeout=120)
    m.login(user, password)
    results = {}
    try:
        m.create(folder)
        now = datetime.now(timezone.utc)
        for i in range(1, n + 1):
            days = i if OPT.reverse_arrival else n - i + 1
            when = imaplib.Time2Internaldate((now - timedelta(days=days)).timestamp())
            typ, _ = m.append(folder, None, when, message(i, n))
            if typ != "OK":
                sys.exit(f"{label}: APPEND {i} failed")
        m.select(folder)
        # The lab answers content searches from the content index: wait until the first, middle and last message are
        # found by their own word, then run the queries twice a minute apart and keep the run only if both agree.
        deadline = time.time() + wait
        while time.time() < deadline:
            found = [len(m.search(None, "BODY", f"zzid{i}x")[1][0].split()) for i in (1, n // 2, n)]
            print(f"[{label}] BODY zzid1/{n // 2}/{n} -> {found}", flush=True)
            if found == [1, 1, 1]:
                break
            time.sleep(15)
        for i in (1, n):
            print(f"[{label}] {m.fetch(str(i), '(INTERNALDATE)')[1][0].decode()}", flush=True)
        first = queries(m)
        if wait:
            time.sleep(60)
            second = queries(m)
            if second != first:
                print(f"[{label}] answers changed between two runs a minute apart:", flush=True)
                for q in QUERIES:
                    if first[q] != second[q]:
                        print(f"    {q}: {first[q]} -> {second[q]}", flush=True)
            results = second
        else:
            results = first
    finally:
        try:
            m.select("INBOX")
            m.delete(folder)
        finally:
            m.logout()
    # The folder is gone (checked on a new connection, the lab drops connections now and then).
    m = imaplib.IMAP4_SSL(host, port, ssl_context=TLS, timeout=120)
    m.login(user, password)
    left = [b for b in m.list()[1] if b"ZZtextsearch" in b]
    m.logout()
    if left:
        print(f"[{label}] scratch folders left: {left}", flush=True)
    return results


def queries(m):
    results = {}
    for q in QUERIES:
        if q.startswith("UID "):
            typ, d = m.uid("SEARCH", q[4:])
        else:
            typ, d = m.search(None, q)
        nums = sorted(int(x) for x in d[0].split()) if typ == "OK" else []
        results[q] = (typ, len(nums), ranges(nums) if not q.startswith("UID ") else f"{len(nums)} uids")
        if q.startswith("UID ") and nums:
            # Map the UIDs to sequence numbers to show which messages they are.
            typ2, d2 = m.fetch("1:*", "(UID)")
            uid2seq = {}
            for line in d2:
                s = line.decode() if isinstance(line, bytes) else line[0].decode()
                seq = int(s.split()[0])
                uid = int(s.split("UID ")[1].rstrip(")"))
                uid2seq[uid] = seq
            results[q] = (typ, len(nums), ranges(sorted(uid2seq.get(u, 0) for u in nums)))
    return results


def spawn(binary, tmp, port):
    cfg = os.path.join(tmp, "exmail.toml")
    with open(cfg, "w") as f:
        f.write(f'hostname = "texch.contoso.com"\ndomains = ["contoso.com"]\ndata_dir = "{tmp}/data"\n[listen]\nimaps = "127.0.0.1:{port}"\n')
    for u in ("reatest1@contoso.com", "reatest2@contoso.com"):
        subprocess.run([binary, "-c", cfg, "user", "add", u, "--name", u.split("@")[0]], input=b"Secret-1\n", check=True, stdout=subprocess.DEVNULL)
    p = subprocess.Popen([binary, "-c", cfg, "serve"], stdout=open(os.path.join(tmp, "log"), "w"), stderr=subprocess.STDOUT)
    for _ in range(100):
        try:
            imaplib.IMAP4_SSL("127.0.0.1", port, ssl_context=TLS, timeout=1).logout()
            return p
        except OSError:
            time.sleep(0.1)
    p.kill()
    sys.exit("exmail did not start; see " + tmp)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--lab", default="192.0.2.104")
    ap.add_argument("--cred-file", default="/srv/exchange/analysis/raw/lab-credentials.txt")
    ap.add_argument("--spawn", help="exmail binary to start privately")
    ap.add_argument("--port", type=int, default=18793)
    ap.add_argument("--n", type=int, default=260)
    ap.add_argument("--wait", type=int, default=900, help="seconds to wait for the lab content index")
    ap.add_argument("--lab-only", action="store_true")
    ap.add_argument("--exmail-only", action="store_true")
    ap.add_argument("--reverse-arrival", action="store_true", help="message 1 arrived last (INTERNALDATE i days ago)")
    ap.add_argument("--rare-from", type=int, default=1, help="first of the five messages that also hold zzrare")
    a = ap.parse_args()
    OPT.reverse_arrival, OPT.rare_from = a.reverse_arrival, a.rare_from
    res = {}
    if not a.exmail_only:
        pw = None
        with open(a.cred_file, encoding="utf-8") as f:
            for line in f:
                u, _, p = line.rstrip("\r\n").partition("\t")
                if u.lower() == USER:
                    pw = p
        res["lab"] = run("lab", a.lab, 993, USER, pw, a.n, a.wait)
    if not a.lab_only:
        tmp = tempfile.mkdtemp(prefix="exmail-imaptext-", dir="/srv/scratch")
        proc = spawn(os.path.abspath(a.spawn), tmp, a.port)
        try:
            res["exmail"] = run("exmail", "127.0.0.1", a.port, USER, "Secret-1", a.n, 0)
        finally:
            proc.terminate()
            proc.wait()
            shutil.rmtree(tmp, ignore_errors=True)
    diff = 0
    for q in QUERIES:
        row = {k: v[q] for k, v in res.items()}
        same = len({str(v) for v in row.values()}) == 1
        diff += not same
        print(("SAME " if same else "DIFF ") + q)
        for k, (typ, cnt, rng) in row.items():
            print(f"    {k:7} {typ} {cnt:4}  {rng}")
    sys.exit(1 if diff and len(res) > 1 else 0)


if __name__ == "__main__":
    main()
