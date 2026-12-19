#!/usr/bin/env python3
"""Builds crates/ex-owa/src/data/nls_sortkeys.bin.z, the Windows sort-key table `peoplesync::sort_key` composes sort keys from.

Exchange computes persona sort keys with `PeopleStringUtils.ComputeSortKey`: `CultureInfo.CompareInfo.GetSortKey(value,
IgnoreCase | IgnoreKanaType | IgnoreWidth)` of the mailbox culture, i.e. the Windows NLS sort key (LCMapStringEx LCMAP_SORTKEY).
The table is the single-character sort key of every BMP code point and of every surrogate code unit (in a pair), taken on the
lab Exchange server (Windows Server 2025, NLS version 00060502, culture en-US) with PowerShell:

    $ci = [Globalization.CultureInfo]::GetCultureInfo('en-US').CompareInfo
    $ci.GetSortKey([string][char]$i, [Globalization.CompareOptions]25).KeyData     # every $i in 0..0xFFFF but the surrogates
    $ci.GetSortKey(<high><low>, 25).KeyData                                          # every high with U+DC00, U+D83D with every low

Input: `bmp` file, lines "<hex code point> <hex key>"; `pairs` file, lines "<hex UTF-16LE of a pair> <hex key>".
Usage: scripts/gen-nls-sortkeys.py bmp-sortkeys.txt pairs-keys.txt crates/ex-owa/src/data/nls_sortkeys.bin.z

A key is: primary weights, 01, diacritic weights (one per primary unit, 02 = none, trailing 02s dropped), 01, case weights
(none: IgnoreCase), 01, East Asian extra weights, 01, special weights (position, weight), 00. Record format (one per code
point, then the 1024 high and the 1024 low surrogates):
  00                       ignorable
  01 u0 u1                 one primary unit, no diacritic
  02 u0 u1 d               one primary unit with diacritic d
  03 n P[n] m D[m]         primary units P (split like `units_of`), diacritics D (one per unit)
  04 d                     nonspacing mark: adds d to the previous unit's diacritic
  05 w0 w1                 special weight (punctuation sorted by position: hyphen, apostrophe)
  06 u0 u1 d small         kana with diacritic d (extra weights C4; small kana also C4 in the first extra section)
  07                       the previous record with the last 16 bits of its primary weights plus one
"""
import struct
import sys
import zlib


def units_of(p):
    u, i = [], 0
    while i < len(p):
        b = p[i]
        n = 3 if 0xA9 <= b <= 0xAF else 4 if b == 0xFD else 8 if (0xC0 <= b <= 0xEC and i + 2 < len(p) and p[i + 2] == 0xFF) else 2
        u.append(p[i:i + n])
        i += n
    return u


def split(k):
    body = k[:-1]
    for slen in (0, 4):
        s = body[len(body) - slen:] if slen else b""
        rest = body[:len(body) - slen]
        if not rest.endswith(b"\x01") or (slen and s[:2] != b"\xff\xff"):
            continue
        rest = rest[:-1]
        j = rest.rfind(1); x = rest[j + 1:]; rest = rest[:j]
        j = rest.rfind(1); c = rest[j + 1:]; rest = rest[:j]
        j = rest.rfind(1); d = rest[j + 1:]; p = rest[:j]
        return p, d, c, x, s
    raise ValueError(k.hex())


def record(k):
    p, d, c, x, s = split(k)
    assert not c, k.hex()
    u = units_of(p)
    if s:
        assert not p and not d and not x, k.hex()
        return b"\x05" + s[2:4]
    if x:
        small = {bytes.fromhex("FF02C4FFC4FF"): 0, bytes.fromhex("C4FF02C4FFC4FF"): 1}[x]
        assert len(p) == 2 and len(d) <= 1, k.hex()
        return b"\x06" + p + (d or b"\x02") + bytes([small])
    if not p:
        if not d:
            return b"\x00"
        assert len(d) == 1, k.hex()
        return b"\x04" + d
    if len(u) == 1 and len(p) == 2:
        return (b"\x01" + p) if not d else (b"\x02" + p + d)
    dd = list(d) + [2] * (len(u) - len(d))
    return b"\x03" + bytes([len(p)]) + p + bytes([len(dd)]) + bytes(dd)


def bump(r):
    """`r` with the last 16 bits of its primary weights plus one (a run of consecutive primaries: CJK, Hangul, Yi, ...)."""
    if r[0] == 1 and r[1:3] != b"\xff\xff":
        return r[:1] + (int.from_bytes(r[1:3], "big") + 1).to_bytes(2, "big")
    if r[0] == 3:
        n = r[1]
        v = int.from_bytes(r[n:n + 2], "big") + 1
        if v <= 0xFFFF:
            return r[:n] + v.to_bytes(2, "big") + r[n + 2:]
    return None


def main():
    bmp = {int(a, 16): bytes.fromhex(b) for a, b in (l.split() for l in open(sys.argv[1]) if l.strip())}
    pairs = {a: bytes.fromhex(b) for a, b in (l.split() for l in open(sys.argv[2]) if l.strip()) if len(a) == 8}
    out = bytearray()
    prev = None
    for cp in range(0x10000):
        r = record(bmp[cp]) if cp in bmp else b"\x00"
        if prev is not None and r == bump(prev):
            out += b"\x07"
        else:
            out += r
        prev = r
    for hi in range(0xD800, 0xDC00):
        k = pairs[struct.pack("<HH", hi, 0xDC00).hex()]
        out += (b"\x02" + k[:2] + k[5:6]) if k.index(1) == 4 else b"\x00"
    for lo in range(0xDC00, 0xE000):
        k = pairs[struct.pack("<HH", 0xD83D, lo).hex()]
        out += b"\x02" + k[2:4] + k[6:7]
    z = zlib.compress(bytes(out), 9)
    open(sys.argv[3], "wb").write(z)
    print(len(out), len(z))


if __name__ == "__main__":
    main()
