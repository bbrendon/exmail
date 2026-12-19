//! A small, defensive MIME structure parser that keeps byte offsets, so that FETCH can serve exact
//! `BODY[section]` ranges and build ENVELOPE / BODYSTRUCTURE.

use crate::parse::{Section, SectionKind};

const MAX_DEPTH: usize = 16;
const MAX_PARTS: usize = 2000;

#[derive(Debug, Clone)]
pub struct Header {
    pub name: String,
    /// Unfolded value, trimmed.
    pub value: String,
    /// Byte range of the raw header including continuation lines and the final line break.
    pub raw: (usize, usize),
}

#[derive(Debug)]
pub enum Kind {
    Leaf,
    Multipart(Vec<Part>),
    Message(Box<Part>),
}

#[derive(Debug)]
pub struct Part {
    /// Start of the header block.
    pub start: usize,
    /// Start of the body (after the blank line).
    pub body: usize,
    pub end: usize,
    pub headers: Vec<Header>,
    pub ctype: String,
    pub subtype: String,
    pub params: Vec<(String, String)>,
    pub kind: Kind,
}

/// Index just after the blank line that ends the header block starting at `start` (or `end`).
fn body_start(data: &[u8], start: usize, end: usize) -> usize {
    let mut i = start;
    while i < end {
        let line_end = data[i..end].iter().position(|&c| c == b'\n').map_or(end, |p| i + p + 1);
        let line = &data[i..line_end];
        if line == b"\r\n" || line == b"\n" {
            return line_end;
        }
        i = line_end;
    }
    end
}

pub fn parse_headers(data: &[u8], start: usize, end: usize) -> Vec<Header> {
    let mut out: Vec<Header> = Vec::new();
    let mut i = start;
    while i < end {
        let line_end = data[i..end].iter().position(|&c| c == b'\n').map_or(end, |p| i + p + 1);
        let line = &data[i..line_end];
        let text = String::from_utf8_lossy(line);
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if trimmed.starts_with([' ', '\t']) {
            if let Some(h) = out.last_mut() {
                h.value.push(' ');
                h.value.push_str(trimmed.trim());
                h.raw.1 = line_end;
            }
        } else if let Some((name, value)) = trimmed.split_once(':')
            && out.len() < 2000 {
                out.push(Header { name: name.trim().to_owned(), value: value.trim().to_owned(), raw: (i, line_end) });
            }
        i = line_end;
    }
    out
}

pub fn header<'a>(headers: &'a [Header], name: &str) -> Option<&'a str> {
    headers.iter().find(|h| h.name.eq_ignore_ascii_case(name)).map(|h| h.value.as_str())
}

/// Splits `type/subtype; k=v; k="v"`.
fn parse_content_type(v: &str) -> (String, String, Vec<(String, String)>) {
    let mut segs = split_params(v).into_iter();
    let first = segs.next().unwrap_or_default();
    let (t, s) = first.split_once('/').unwrap_or((first.as_str(), ""));
    let params = segs
        .filter_map(|p| {
            let (k, val) = p.split_once('=')?;
            let val = val.trim();
            let val = if val.starts_with('"') && val.ends_with('"') && val.len() >= 2 {
                val[1..val.len() - 1].replace("\\\"", "\"").replace("\\\\", "\\")
            } else {
                val.to_owned()
            };
            Some((k.trim().to_ascii_lowercase(), val))
        })
        .collect();
    (t.trim().to_ascii_lowercase(), s.trim().to_ascii_lowercase(), params)
}

/// Splits on `;` outside quotes.
fn split_params(v: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut esc = false;
    for c in v.chars() {
        if esc {
            cur.push(c);
            esc = false;
            continue;
        }
        match c {
            '\\' if quoted => {
                cur.push(c);
                esc = true;
            }
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            ';' if !quoted => out.push(std::mem::take(&mut cur).trim().to_owned()),
            _ => cur.push(c),
        }
    }
    out.push(cur.trim().to_owned());
    out
}

pub fn parse_message(data: &[u8]) -> Part {
    let mut count = 0;
    parse_part(data, 0, data.len(), 0, false, &mut count)
}

fn parse_part(data: &[u8], start: usize, end: usize, depth: usize, digest: bool, count: &mut usize) -> Part {
    *count += 1;
    let body = body_start(data, start, end);
    let headers = parse_headers(data, start, body);
    let default = if digest { "message/rfc822" } else { "text/plain" };
    let (ctype, subtype, params) = parse_content_type(header(&headers, "content-type").unwrap_or(default));
    let (ctype, subtype) = if ctype.is_empty() || subtype.is_empty() { ("text".into(), "plain".into()) } else { (ctype, subtype) };
    let mut part = Part { start, body, end, headers, ctype, subtype, params, kind: Kind::Leaf };
    if depth >= MAX_DEPTH || *count >= MAX_PARTS {
        return part;
    }
    if part.ctype == "multipart" {
        if let Some(b) = part.params.iter().find(|(k, _)| k == "boundary").map(|(_, v)| v.clone())
            && !b.is_empty() {
                let is_digest = part.subtype == "digest";
                let mut children = Vec::new();
                for (s, e) in split_multipart(data, body, end, &b) {
                    if *count >= MAX_PARTS {
                        break;
                    }
                    children.push(parse_part(data, s, e, depth + 1, is_digest, count));
                }
                part.kind = Kind::Multipart(children);
            }
    } else if part.ctype == "message" && (part.subtype == "rfc822" || part.subtype == "global") {
        part.kind = Kind::Message(Box::new(parse_part(data, body, end, depth + 1, false, count)));
    }
    part
}

fn split_multipart(data: &[u8], start: usize, end: usize, boundary: &str) -> Vec<(usize, usize)> {
    let delim = format!("--{boundary}");
    let delim = delim.as_bytes();
    let mut parts = Vec::new();
    let mut cur_start: Option<usize> = None;
    let mut i = start;
    while i < end {
        let line_end = data[i..end].iter().position(|&c| c == b'\n').map_or(end, |p| i + p + 1);
        let line = &data[i..line_end];
        if line.starts_with(delim) {
            let rest = &line[delim.len()..];
            let close = rest.starts_with(b"--");
            let rest = if close { &rest[2..] } else { rest };
            if rest.iter().all(|c| matches!(c, b' ' | b'\t' | b'\r' | b'\n')) {
                if let Some(s) = cur_start.take() {
                    // The line break before the delimiter belongs to the delimiter.
                    let mut e = i;
                    if e > s && data[e - 1] == b'\n' {
                        e -= 1;
                        if e > s && data[e - 1] == b'\r' {
                            e -= 1;
                        }
                    }
                    parts.push((s, e));
                }
                if close {
                    return parts;
                }
                cur_start = Some(line_end);
            }
        }
        i = line_end;
    }
    if let Some(s) = cur_start {
        parts.push((s, end));
    }
    parts
}

impl Part {
    /// Resolves a numeric part path. Returns the part found.
    pub fn find(&self, path: &[u32]) -> Option<&Part> {
        let mut cur = self;
        for (i, &n) in path.iter().enumerate() {
            let n = n as usize;
            // Numbers below the root address the parts of an embedded message.
            let container = match &cur.kind {
                Kind::Message(inner) if i > 0 => inner.as_ref(),
                _ => cur,
            };
            match &container.kind {
                Kind::Multipart(ch) => cur = ch.get(n.checked_sub(1)?)?,
                _ => {
                    // A non-multipart message (or part) has exactly one part, "1".
                    if n == 1 && (i == 0 || matches!(cur.kind, Kind::Message(_))) {
                        cur = container;
                    } else {
                        return None;
                    }
                }
            }
        }
        Some(cur)
    }
}

/// Bytes selected by a BODY[...] section (without partial slicing). `None` means the section does not exist.
pub fn section_bytes(data: &[u8], root: &Part, sec: &Section) -> Option<Vec<u8>> {
    let target = root.find(&sec.path)?;
    let slice = |s: usize, e: usize| data[s.min(data.len())..e.min(data.len())].to_vec();
    // For HEADER/TEXT with a path the part must be a message/rfc822; use the embedded message.
    let msg: &Part = if sec.path.is_empty() {
        root
    } else {
        match &target.kind {
            Kind::Message(inner) => inner,
            _ => target,
        }
    };
    Some(match &sec.kind {
        SectionKind::Whole => {
            if sec.path.is_empty() {
                slice(0, data.len())
            } else {
                slice(target.body, target.end)
            }
        }
        // Live capture: `1.MIME` of a message that is not multipart has no such part.
        SectionKind::Mime => {
            if !matches!(root.kind, Kind::Multipart(_)) && sec.path == [1] {
                return None;
            }
            slice(target.start, target.body)
        }
        SectionKind::Header => {
            if !sec.path.is_empty() && !matches!(target.kind, Kind::Message(_)) {
                return None;
            }
            slice(msg.start, msg.body)
        }
        SectionKind::Text => {
            if !sec.path.is_empty() && !matches!(target.kind, Kind::Message(_)) {
                return None;
            }
            slice(msg.body, msg.end)
        }
        SectionKind::HeaderFields(names) | SectionKind::HeaderFieldsNot(names) => {
            if !sec.path.is_empty() && !matches!(target.kind, Kind::Message(_)) {
                return None;
            }
            let want = matches!(sec.kind, SectionKind::HeaderFields(_));
            let mut out = Vec::new();
            for h in &msg.headers {
                let listed = names.iter().any(|n| n.eq_ignore_ascii_case(&h.name));
                if listed == want {
                    out.extend_from_slice(&data[h.raw.0..h.raw.1.min(data.len())]);
                    if !out.ends_with(b"\n") {
                        out.extend_from_slice(b"\r\n");
                    }
                }
            }
            out.extend_from_slice(b"\r\n");
            out
        }
    })
}

// ---------------------------------------------------------------------------------------------- output

/// Quoted string, or a literal when the text cannot be quoted.
pub fn imap_string(s: &[u8]) -> Vec<u8> {
    let plain = s.iter().all(|&c| (0x20..0x7f).contains(&c) || c == b'\t');
    if plain && s.len() < 1024 {
        let mut out = Vec::with_capacity(s.len() + 2);
        out.push(b'"');
        for &c in s {
            if c == b'"' || c == b'\\' {
                out.push(b'\\');
            }
            out.push(c);
        }
        out.push(b'"');
        out
    } else {
        let mut out = format!("{{{}}}\r\n", s.len()).into_bytes();
        out.extend_from_slice(s);
        out
    }
}

pub fn nstring(s: Option<&str>) -> Vec<u8> {
    match s {
        Some(s) => imap_string(s.as_bytes()),
        None => b"NIL".to_vec(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addr {
    pub name: Option<String>,
    pub mailbox: Option<String>,
    pub host: Option<String>,
}

fn strip_comments(s: &str) -> (String, Option<String>) {
    let mut out = String::new();
    let mut comment = String::new();
    let mut depth = 0;
    let mut quoted = false;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            if depth > 0 { comment.push(c) } else { out.push(c) }
            esc = false;
            continue;
        }
        match c {
            '\\' => {
                esc = true;
                if depth == 0 && quoted {
                    // keep escapes for the later unquote step
                    out.push(c);
                }
            }
            '"' if depth == 0 => {
                quoted = !quoted;
                out.push(c);
            }
            '(' if !quoted => {
                if depth > 0 {
                    comment.push(c);
                }
                depth += 1;
            }
            ')' if !quoted && depth > 0 => {
                depth -= 1;
                if depth > 0 {
                    comment.push(c);
                }
            }
            _ if depth > 0 => comment.push(c),
            _ => out.push(c),
        }
    }
    let comment = comment.trim().to_owned();
    (out, if comment.is_empty() { None } else { Some(comment) })
}

fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let mut out = String::new();
        let mut esc = false;
        for c in s[1..s.len() - 1].chars() {
            if esc {
                out.push(c);
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else {
                out.push(c);
            }
        }
        out
    } else {
        s.to_owned()
    }
}

fn split_addr(a: &str) -> (Option<String>, Option<String>) {
    let a = a.trim();
    if a.is_empty() {
        return (None, None);
    }
    match a.rsplit_once('@') {
        Some((m, h)) => (Some(unquote(m)), Some(h.trim().to_owned())),
        None => (Some(unquote(a)), None),
    }
}

fn parse_one(seg: &str) -> Option<Addr> {
    let (clean, comment) = strip_comments(seg);
    let clean = clean.trim();
    if clean.is_empty() {
        return None;
    }
    if let (Some(l), Some(r)) = (clean.rfind('<'), clean.rfind('>'))
        && l < r {
            let display = unquote(clean[..l].trim());
            let (mailbox, host) = split_addr(&clean[l + 1..r]);
            let name = if display.is_empty() { comment } else { Some(display) };
            return Some(Addr { name, mailbox, host: Some(host.unwrap_or_else(|| MISSING_HOST.to_owned())) });
        }
    if !clean.contains('@') && clean.contains(char::is_whitespace) {
        return Some(Addr { name: Some(unquote(clean)), mailbox: None, host: Some(MISSING_HOST.to_owned()) });
    }
    let (mailbox, host) = split_addr(clean);
    Some(Addr { name: comment, mailbox, host: Some(host.unwrap_or_else(|| MISSING_HOST.to_owned())) })
}

const MISSING_HOST: &str = ".MISSING-HOST-NAME.";

/// Parses an RFC 5322 address list, including group syntax (group start/end are emitted as RFC 3501
/// requires: `(NIL NIL "group" NIL)` ... `(NIL NIL NIL NIL)`).
pub fn parse_addresses(v: &str) -> Vec<Addr> {
    let mut out = Vec::new();
    let mut seg = String::new();
    let (mut quoted, mut angle, mut esc, mut comment) = (false, false, false, 0usize);
    let mut in_group = false;
    for c in v.chars() {
        if esc {
            seg.push(c);
            esc = false;
            continue;
        }
        match c {
            '\\' if quoted || comment > 0 => {
                seg.push(c);
                esc = true;
            }
            '"' if comment == 0 => {
                quoted = !quoted;
                seg.push(c);
            }
            '(' if !quoted => {
                comment += 1;
                seg.push(c);
            }
            ')' if !quoted && comment > 0 => {
                comment -= 1;
                seg.push(c);
            }
            '<' if !quoted && comment == 0 => {
                angle = true;
                seg.push(c);
            }
            '>' if !quoted && comment == 0 => {
                angle = false;
                seg.push(c);
            }
            ':' if !quoted && !angle && comment == 0 && !in_group => {
                in_group = true;
                out.push(Addr { name: None, mailbox: Some(unquote(seg.trim())), host: None });
                seg.clear();
            }
            ';' if !quoted && !angle && comment == 0 && in_group => {
                out.extend(parse_one(&seg));
                seg.clear();
                in_group = false;
                out.push(Addr { name: None, mailbox: None, host: None });
            }
            ',' if !quoted && !angle && comment == 0 => {
                out.extend(parse_one(&seg));
                seg.clear();
            }
            _ => seg.push(c),
        }
        if out.len() > 1000 {
            break;
        }
    }
    out.extend(parse_one(&seg));
    if in_group {
        out.push(Addr { name: None, mailbox: None, host: None });
    }
    out
}

fn addr_list(v: Option<&str>) -> Vec<u8> {
    let Some(v) = v else { return b"NIL".to_vec() };
    let addrs = parse_addresses(v);
    if addrs.is_empty() {
        return b"NIL".to_vec();
    }
    let mut out = b"(".to_vec();
    for a in addrs {
        out.push(b'(');
        out.extend(nstring(a.name.as_deref()));
        out.extend_from_slice(b" NIL ");
        out.extend(nstring(a.mailbox.as_deref()));
        out.push(b' ');
        out.extend(nstring(a.host.as_deref()));
        out.push(b')');
    }
    out.push(b')');
    out
}

pub fn envelope(p: &Part) -> Vec<u8> {
    let h = |n: &str| header(&p.headers, n);
    let from = h("from");
    let mut out = b"(".to_vec();
    out.extend(nstring(h("date")));
    out.push(b' ');
    out.extend(nstring(h("subject")));
    // Live capture: Exchange leaves Sender and Reply-To NIL when the headers are absent (no From fallback).
    let _ = from;
    for name in ["from", "sender", "reply-to", "to", "cc", "bcc"] {
        out.push(b' ');
        out.extend(addr_list(h(name)));
    }
    out.push(b' ');
    out.extend(nstring(h("in-reply-to")));
    out.push(b' ');
    out.extend(nstring(h("message-id")));
    out.push(b')');
    out
}

fn params(p: &[(String, String)]) -> Vec<u8> {
    if p.is_empty() {
        return b"NIL".to_vec();
    }
    let mut out = b"(".to_vec();
    for (i, (k, v)) in p.iter().enumerate() {
        if i > 0 {
            out.push(b' ');
        }
        out.extend(imap_string(k.as_bytes()));
        out.push(b' ');
        out.extend(imap_string(v.as_bytes()));
    }
    out.push(b')');
    out
}

fn disposition(p: &Part) -> Vec<u8> {
    let Some(v) = header(&p.headers, "content-disposition") else { return b"NIL".to_vec() };
    let (t, rest, ps) = parse_content_type(v);
    let _ = rest;
    if t.is_empty() {
        return b"NIL".to_vec();
    }
    let mut out = b"(".to_vec();
    out.extend(imap_string(t.as_bytes()));
    out.push(b' ');
    out.extend(params(&ps));
    out.push(b')');
    out
}

fn count_lines(b: &[u8]) -> usize {
    b.iter().filter(|&&c| c == b'\n').count()
}

/// BODYSTRUCTURE (`extended`) or BODY (not extended).
pub fn bodystructure(data: &[u8], p: &Part, extended: bool) -> Vec<u8> {
    let mut out = b"(".to_vec();
    match &p.kind {
        Kind::Multipart(children) => {
            for c in children {
                out.extend(bodystructure(data, c, extended));
            }
            if children.is_empty() {
                // A multipart without usable children: present it as an empty text part.
                out.extend_from_slice(b"(\"TEXT\" \"PLAIN\" NIL NIL NIL \"7BIT\" 0 0)");
            }
            out.push(b' ');
            out.extend(imap_string(p.subtype.to_ascii_lowercase().as_bytes()));
            if extended {
                out.push(b' ');
                out.extend(params(&p.params));
                out.push(b' ');
                out.extend(nstring(header(&p.headers, "content-description")));
                out.push(b' ');
                out.extend(nstring(header(&p.headers, "content-language")));
            }
        }
        _ => {
            // Live capture: media type and subtype are lower case ("text" "plain").
            out.extend(imap_string(p.ctype.to_ascii_lowercase().as_bytes()));
            out.push(b' ');
            out.extend(imap_string(p.subtype.to_ascii_lowercase().as_bytes()));
            out.push(b' ');
            out.extend(params(&p.params));
            out.push(b' ');
            out.extend(nstring(header(&p.headers, "content-id")));
            out.push(b' ');
            out.extend(nstring(header(&p.headers, "content-description")));
            out.push(b' ');
            // The header value as written; `7BIT` when there is none.
            let enc = header(&p.headers, "content-transfer-encoding").unwrap_or("7BIT");
            out.extend(imap_string(enc.as_bytes()));
            // The line break before the next boundary belongs to the part's size.
            let end = p.end.min(data.len());
            let end = if data[end..].starts_with(b"\r\n") { end + 2 } else { end };
            let body = &data[p.body.min(end)..end];
            out.extend(format!(" {}", body.len()).into_bytes());
            match &p.kind {
                Kind::Message(inner) => {
                    out.push(b' ');
                    out.extend(envelope(inner));
                    out.push(b' ');
                    out.extend(bodystructure(data, inner, extended));
                    out.extend(format!(" {}", count_lines(body)).into_bytes());
                }
                _ if p.ctype == "text" => out.extend(format!(" {}", count_lines(body)).into_bytes()),
                _ => {}
            }
            if extended {
                // md5, disposition, language, location
                out.push(b' ');
                out.extend(nstring(header(&p.headers, "content-md5")));
                out.push(b' ');
                out.extend(disposition(p));
                out.push(b' ');
                out.extend(nstring(header(&p.headers, "content-language")));
                out.push(b' ');
                out.extend(nstring(header(&p.headers, "content-location")));
            }
        }
    }
    out.push(b')');
    out
}

// ---------------------------------------------------------------------------------------------- search text

fn decode_base64(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for &c in s {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

fn decode_qp(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'=' {
            if i + 2 < s.len() && s[i + 1].is_ascii_hexdigit() && s[i + 2].is_ascii_hexdigit() {
                let h = std::str::from_utf8(&s[i + 1..i + 3]).unwrap_or("00");
                out.push(u8::from_str_radix(h, 16).unwrap_or(b'?'));
                i += 3;
                continue;
            }
            // soft line break
            if s[i + 1..].starts_with(b"\r\n") {
                i += 3;
                continue;
            }
            if s[i + 1..].starts_with(b"\n") {
                i += 2;
                continue;
            }
        }
        out.push(s[i]);
        i += 1;
    }
    out
}

/// The searchable text of a message body: text parts decoded from their transfer encoding (non-text
/// leaves are skipped). Non-UTF-8 charsets are decoded as Latin-1 / lossy UTF-8.
pub fn body_text(data: &[u8], root: &Part) -> String {
    fn walk(data: &[u8], p: &Part, out: &mut String) {
        match &p.kind {
            Kind::Multipart(ch) => ch.iter().for_each(|c| walk(data, c, out)),
            Kind::Message(inner) => walk(data, inner, out),
            Kind::Leaf if p.ctype == "text" => {
                let raw = &data[p.body.min(data.len())..p.end.min(data.len())];
                let enc = header(&p.headers, "content-transfer-encoding").unwrap_or("").to_ascii_lowercase();
                let bytes = match enc.as_str() {
                    "base64" => decode_base64(raw),
                    "quoted-printable" => decode_qp(raw),
                    _ => raw.to_vec(),
                };
                let charset = p.params.iter().find(|(k, _)| k == "charset").map(|(_, v)| v.to_ascii_lowercase());
                match charset.as_deref() {
                    Some("iso-8859-1") | Some("latin1") | Some("windows-1252") => {
                        out.extend(bytes.iter().map(|&b| b as char));
                    }
                    _ => out.push_str(&String::from_utf8_lossy(&bytes)),
                }
                out.push('\n');
            }
            _ => {}
        }
    }
    let mut s = String::new();
    walk(data, root, &mut s);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const MSG: &[u8] = b"From: \"Alice A\" <alice@example.com>\r\nTo: bob@example.com, Group: carol@example.com;\r\n\
Subject: Hi\r\n there\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"XX\"\r\n\r\n\
preamble\r\n--XX\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello\r\nworld\r\n--XX\r\n\
Content-Type: application/octet-stream; name=\"a.bin\"\r\nContent-Disposition: attachment; filename=\"a.bin\"\r\n\
Content-Transfer-Encoding: base64\r\n\r\nAAEC\r\n--XX--\r\nepilogue\r\n";

    #[test]
    fn structure_and_sections() {
        let root = parse_message(MSG);
        let Kind::Multipart(ch) = &root.kind else { panic!() };
        assert_eq!(ch.len(), 2);
        let sec = |path: Vec<u32>, kind| section_bytes(MSG, &root, &Section { path, kind }).unwrap();
        assert_eq!(sec(vec![1], SectionKind::Whole), b"Hello\r\nworld");
        assert_eq!(sec(vec![2], SectionKind::Whole), b"AAEC");
        assert!(sec(vec![1], SectionKind::Mime).starts_with(b"Content-Type: text/plain"));
        assert_eq!(
            sec(vec![], SectionKind::HeaderFields(vec!["subject".into()])),
            b"Subject: Hi\r\n there\r\n\r\n"
        );
        assert!(section_bytes(MSG, &root, &Section { path: vec![3], kind: SectionKind::Whole }).is_none());
        let bs = String::from_utf8(bodystructure(MSG, &root, true)).unwrap();
        assert!(bs.starts_with("((\"text\" \"plain\" (\"charset\" \"utf-8\") NIL NIL \"7BIT\" 14 2 NIL NIL NIL NIL)"), "{bs}");
        // Encoding and disposition keep the case they were written in; sizes include the closing line break.
        assert!(bs.contains("\"base64\" 6 NIL (\"attachment\" (\"filename\" \"a.bin\")) NIL NIL)"), "{bs}");
        assert!(bs.ends_with(" \"mixed\" (\"boundary\" \"XX\") NIL NIL)"), "{bs}");
        let plain = String::from_utf8(bodystructure(MSG, &root, false)).unwrap();
        assert!(plain.ends_with(" \"mixed\")"), "{plain}");
        // A message that is not multipart has no part `1.MIME`.
        let single = b"Subject: x\r\n\r\nbody\r\n";
        let r = parse_message(single);
        assert!(section_bytes(single, &r, &Section { path: vec![1], kind: SectionKind::Mime }).is_none());
        assert_eq!(section_bytes(single, &r, &Section { path: vec![1], kind: SectionKind::Whole }).unwrap(), b"body\r\n");
    }

    #[test]
    fn envelope_and_addresses() {
        let root = parse_message(MSG);
        let env = String::from_utf8(envelope(&root)).unwrap();
        assert!(env.starts_with("(NIL \"Hi there\" ((\"Alice A\" NIL \"alice\" \"example.com\"))"), "{env}");
        assert!(env.contains("(NIL NIL \"Group\" NIL)((NIL NIL \"carol\" \"example.com\"))(NIL NIL NIL NIL)") || env.contains("(NIL NIL \"Group\" NIL)(NIL NIL \"carol\" \"example.com\")(NIL NIL NIL NIL)"), "{env}");
        let a = parse_addresses("Bob (Robert) <bob@x.org>, c@y.org");
        assert_eq!(a[0].name.as_deref(), Some("Bob"));
        assert_eq!(a[1].host.as_deref(), Some("y.org"));
    }

    #[test]
    fn nested_message_and_hostile_input() {
        let m = b"Content-Type: message/rfc822\r\n\r\nSubject: inner\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\r\nx\r\n--b--\r\n";
        let root = parse_message(m);
        let s = |path: Vec<u32>, kind| section_bytes(m, &root, &Section { path, kind });
        assert_eq!(s(vec![1], SectionKind::Header).unwrap().len(), b"Subject: inner\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n".len());
        assert_eq!(s(vec![1, 1], SectionKind::Whole).unwrap(), b"x");
        // Garbage must not panic.
        for junk in [&b""[..], b"\r\n", b"Content-Type: multipart/mixed; boundary=\r\n\r\n--", b"::::\n\n\n"] {
            let r = parse_message(junk);
            let _ = bodystructure(junk, &r, true);
            let _ = envelope(&r);
        }
        assert_eq!(body_text(MSG, &parse_message(MSG)).trim(), "Hello\r\nworld");
    }
}
