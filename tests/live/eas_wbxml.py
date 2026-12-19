"""Minimal WBXML codec for the ActiveSync code pages (tags from analysis/schemas/activesync/wbxml-codepages.tsv).

Elements are `E("AirSync:Sync", children...)`; a child written without a `Page:` prefix inherits its parent's page.
Text children are plain strings, binary payloads are `bytes` (OPAQUE).
"""
import os

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
TSV = os.path.join(ROOT, "analysis", "schemas", "activesync", "wbxml-codepages.tsv")

_PAGE_NAME, _NAME_TOKEN, _TOKEN_NAME = {}, {}, {}
for _i, _line in enumerate(open(TSV, encoding="utf-8")):
    if _i == 0:
        continue
    _p, _ns, _tag, _hex, _dec = _line.rstrip("\n").split("\t")
    _p, _tok = int(_p), int(_dec)
    _PAGE_NAME[_p] = _ns.rstrip(":")
    _NAME_TOKEN[(_ns.rstrip(":"), _tag)] = (_p, _tok)
    _TOKEN_NAME[(_p, _tok)] = (_ns.rstrip(":"), _tag)
_NAME_PAGE = {v: k for k, v in _PAGE_NAME.items()}


class El:
    def __init__(self, name, *children):
        self.name = name  # "Page:Tag"
        self.children = []
        for c in children:
            if isinstance(c, (list, tuple)):
                self.children.extend(c)
            elif c is not None:
                self.children.append(c)

    @property
    def tag(self):
        return self.name.split(":", 1)[1]

    @property
    def text(self):
        for c in self.children:
            if isinstance(c, (str, bytes)):
                return c
        return None

    def find(self, name):
        return next(self.find_all(name), None)

    def find_all(self, name):
        for c in self.children:
            if isinstance(c, El) and (c.name == name or c.tag == name):
                yield c

    def get(self, name, default=None):
        e = self.find(name)
        return default if e is None else (e.text if e.text is not None else "")

    def dump(self, indent=0, mask=(), out=None):
        out = [] if out is None else out
        pad = "  " * indent
        kids = [c for c in self.children if isinstance(c, El)]
        txt = self.text
        if txt is not None and not kids:
            if self.tag in mask:
                txt = "<masked>"
            if isinstance(txt, bytes):
                txt = f"<{len(txt)} bytes>"
            out.append(f"{pad}{self.tag}={txt!r}")
        elif not kids:
            out.append(f"{pad}{self.tag}")
        else:
            out.append(f"{pad}{self.tag}")
            for k in kids:
                k.dump(indent + 1, mask, out)
        return out


def E(name, *children):
    return El(name, *children)


def _resolve(el, parent_ns):
    if ":" in el.name:
        ns, tag = el.name.split(":", 1)
    else:
        ns, tag = parent_ns, el.name
    return ns, tag


def encode(root):
    out = bytearray([0x03, 0x01, 0x6A, 0x00])
    cur = [0]

    def mb(n):
        b = [n & 0x7F]
        n >>= 7
        while n:
            b.append((n & 0x7F) | 0x80)
            n >>= 7
        return bytes(reversed(b))

    def emit(el, parent_ns):
        ns, tag = _resolve(el, parent_ns)
        page, tok = _NAME_TOKEN[(ns, tag)]
        if page != cur[0]:
            out.extend([0x00, page])
            cur[0] = page
        kids = el.children
        out.append(tok | (0x40 if kids else 0))
        for c in kids:
            if isinstance(c, El):
                emit(c, ns)
            elif isinstance(c, bytes):
                out.append(0xC3)
                out.extend(mb(len(c)))
                out.extend(c)
            else:
                out.append(0x03)
                out.extend(str(c).encode("utf-8"))
                out.append(0x00)
        if kids:
            out.append(0x01)

    emit(root, "")
    return bytes(out)


def decode(data):
    if data[:4] != bytes([0x03, 0x01, 0x6A, 0x00]):
        raise ValueError("bad header " + data[:4].hex())
    i, page = 4, 0
    stack, root = [], None
    n = len(data)
    while i < n:
        b = data[i]
        i += 1
        if b == 0x00:
            page = data[i]
            i += 1
        elif b == 0x01:
            stack.pop()
        elif b == 0x03:
            j = data.index(0, i)
            stack[-1].children.append(data[i:j].decode("utf-8"))
            i = j + 1
        elif b == 0xC3:
            ln, shift = 0, 0
            while True:
                c = data[i]
                i += 1
                ln = (ln << 7) | (c & 0x7F)
                if not c & 0x80:
                    break
            stack[-1].children.append(bytes(data[i:i + ln]))
            i += ln
        else:
            ns, tag = _TOKEN_NAME[(page, b & 0x3F)]
            el = El(f"{ns}:{tag}")
            if stack:
                stack[-1].children.append(el)
            else:
                root = el
            if b & 0x40:
                stack.append(el)
    return root
