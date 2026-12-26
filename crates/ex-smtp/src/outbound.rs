//! The MIME Exchange puts on the wire for a message a mailbox client submitted.
//!
//! A mailbox client (MAPI, EWS, OWA, ActiveSync) hands Exchange an item, not a MIME stream. The store driver
//! converts that item with `ItemToMimeConverter` and the transport relays the result: the client's bytes never
//! leave the organization as they came in. The converter writes the headers from item properties in a fixed
//! order, takes the display names of resolved participants from the directory, names the multipart boundaries
//! after the Message-ID and picks the transfer encoding of every body part itself.
//!
//! [`render`] applies the same conversion to the MIME the client sent: it parses it, drops what the converter
//! does not carry over (`Received`, the `X-MS-Exchange-Organization-*` family, ...) and writes it again. SMTP
//! submission on port 587 is not converted; Exchange relays that MIME as received.
//!
//! Not ported: charset detection (the charset the client declared is trusted, as `InternetCpid` is), the plain
//! text rendering of an HTML only body, TNEF, and the creation and modification dates of attachments.

use crate::mime;
use base64::Engine;
use std::collections::HashMap;

/// What the converter needs to know besides the message.
pub struct Ctx<'a> {
    /// The display name the directory has for an address of ours (a mailbox, a group or a contact).
    pub display_name: &'a (dyn Fn(&str) -> Option<String> + Sync),
    /// Domain of the sender's primary address, for a Message-ID the client left out.
    pub sender_domain: &'a str,
    /// `MessageSentRepresentingType`: 0, 1 (SendAs) or 2 (SendOnBehalfOf).
    pub representing: u8,
    /// The stored `PidTagConversationIndex` of the calendar item a meeting request, response or cancellation is for:
    /// the message carries it as its `Thread-Index`. `None` for plain mail (a `Thread-Index` of the client, else new).
    pub conversation_index: Option<Vec<u8>>,
    /// The sender mailbox's cultures (`MailboxSession.InternalGetMailboxCultures`), for the `Accept-Language` of a
    /// message that has none. Empty: the product default only.
    pub languages: Vec<String>,
}

/// `Accept-Language` of a submitted message without one: the mailbox's cultures, then the process culture and the
/// product default (both en-US), each once.
// MailboxSession.InternalGetMailboxCultures (session culture, `PreferredCultures`, CurrentCulture, productDefaultCulture,
// distinct, no invariant culture).
pub fn accept_language(languages: &[String]) -> String {
    let mut list: Vec<&str> = Vec::new();
    for l in languages.iter().map(String::as_str).chain(["en-US"]) {
        if !l.is_empty() && !list.iter().any(|x| x.eq_ignore_ascii_case(l)) {
            list.push(l);
        }
    }
    list.join(", ")
}

const MAX_DEPTH: usize = 16;
const MAX_PARTS: usize = 2000;
/// Longest line of a header before the writer starts a continuation line.
const FOLD: usize = 76;

#[derive(Debug, Clone)]
struct Hdr {
    name: String,
    /// Unfolded value without the leading space.
    value: String,
    /// The lines as they were, with their terminators.
    raw: Vec<u8>,
}

#[derive(Debug)]
struct Part {
    hdrs: Vec<Hdr>,
    /// Body bytes as the client wrote them (without the line break before the next delimiter).
    body: Vec<u8>,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Leaf,
    /// Written back as it came: signed and encrypted content, embedded messages, TNEF.
    Verbatim,
    Multi(Vec<Part>),
}

fn parse_headers(head: &[u8]) -> Vec<Hdr> {
    let mut out: Vec<Hdr> = Vec::new();
    for line in head.split_inclusive(|&b| b == b'\n') {
        if matches!(line.first(), Some(b' ' | b'\t')) {
            if let Some(h) = out.last_mut() {
                h.value.push(' ');
                h.value.push_str(String::from_utf8_lossy(line).trim());
                h.raw.extend_from_slice(line);
            }
        } else if let Some(c) = line.iter().position(|&b| b == b':') {
            let name = String::from_utf8_lossy(&line[..c]).trim().to_owned();
            if !name.is_empty() {
                let value = String::from_utf8_lossy(&line[c + 1..]).trim().to_owned();
                out.push(Hdr { name, value, raw: line.to_vec() });
            }
        }
    }
    out
}

fn find<'a>(h: &'a [Hdr], name: &str) -> Option<&'a Hdr> {
    h.iter().find(|x| x.name.eq_ignore_ascii_case(name))
}

/// `type/subtype` (lower case) and the parameters (names lower case) of a Content-Type style value.
fn parse_ct(v: &str) -> (String, Vec<(String, String)>) {
    let mut it = split_params(v).into_iter();
    let ty = it.next().unwrap_or_default().trim().to_ascii_lowercase();
    let params = it
        .filter_map(|p| {
            let (n, val) = p.split_once('=')?;
            let val = val.trim();
            let val = match val.strip_prefix('"') {
                Some(r) => unescape(r.rsplit_once('"').map_or(r, |(a, _)| a)),
                None => val.to_owned(),
            };
            Some((n.trim().to_ascii_lowercase(), val))
        })
        .collect();
    (ty, params)
}

fn unescape(s: &str) -> String {
    let mut o = String::new();
    let mut esc = false;
    for c in s.chars() {
        if esc {
            o.push(c);
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else {
            o.push(c);
        }
    }
    o
}

/// Splits at `;` outside quotes.
fn split_params(v: &str) -> Vec<String> {
    let (mut out, mut cur, mut q, mut esc) = (Vec::new(), String::new(), false, false);
    for c in v.chars() {
        if esc {
            cur.push(c);
            esc = false;
            continue;
        }
        match c {
            '\\' if q => {
                cur.push(c);
                esc = true;
            }
            '"' => {
                q = !q;
                cur.push(c);
            }
            ';' if !q => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out.retain(|s| !s.trim().is_empty());
    out
}

fn param<'a>(p: &'a [(String, String)], name: &str) -> Option<&'a str> {
    p.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
}

fn ct_of(h: &[Hdr]) -> (String, Vec<(String, String)>) {
    find(h, "content-type").map(|x| parse_ct(&x.value)).unwrap_or_default()
}

/// Splits `bytes` into the header block and the body.
fn split_head(bytes: &[u8]) -> (&[u8], &[u8]) {
    let (end, start) = mime::header_block(bytes);
    (&bytes[..end], &bytes[start.min(bytes.len())..])
}

fn parse_part(bytes: &[u8], depth: usize, count: &mut usize) -> Option<Part> {
    *count += 1;
    if *count > MAX_PARTS || depth > MAX_DEPTH {
        return None;
    }
    let (head, body) = split_head(bytes);
    let hdrs = parse_headers(head);
    let (ty, params) = ct_of(&hdrs);
    if let Some(sub) = ty.strip_prefix("multipart/") {
        if !matches!(sub, "signed" | "encrypted")
            && let Some(b) = param(&params, "boundary").filter(|b| !b.is_empty())
            && let Some(children) = parse_children(body, b, depth, count)
        {
            return Some(Part { hdrs, body: Vec::new(), kind: Kind::Multi(children) });
        }
        return Some(Part { hdrs, body: body.to_vec(), kind: Kind::Verbatim });
    }
    let verbatim = ty.starts_with("message/") || ty.contains("pkcs7") || ty == "application/ms-tnef";
    Some(Part { hdrs, body: body.to_vec(), kind: if verbatim { Kind::Verbatim } else { Kind::Leaf } })
}

/// The parts between the delimiter lines of `boundary`; `None` when the body has no closing delimiter.
fn parse_children(body: &[u8], boundary: &str, depth: usize, count: &mut usize) -> Option<Vec<Part>> {
    let delim = format!("--{boundary}");
    let delim = delim.as_bytes();
    let mut lines: Vec<(usize, usize)> = Vec::new(); // (line start, line end incl. terminator) of the delimiters
    let mut closed = false;
    let mut pos = 0;
    while pos < body.len() {
        let eol = body[pos..].iter().position(|&b| b == b'\n').map_or(body.len(), |i| pos + i + 1);
        let line = &body[pos..eol];
        if line.starts_with(delim) {
            let rest: Vec<u8> = line[delim.len()..].iter().copied().filter(|b| !matches!(b, b'\r' | b'\n' | b' ' | b'\t')).collect();
            if rest.is_empty() {
                lines.push((pos, eol));
            } else if rest == b"--" {
                lines.push((pos, eol));
                closed = true;
                break;
            }
        }
        pos = eol;
    }
    if !closed || lines.len() < 2 {
        return None;
    }
    let mut out = Vec::new();
    for w in lines.windows(2) {
        let (from, to) = (w[0].1, w[1].0);
        let mut chunk = &body[from..to.max(from)];
        // The line break before a delimiter belongs to the delimiter.
        chunk = chunk.strip_suffix(b"\n").unwrap_or(chunk);
        chunk = chunk.strip_suffix(b"\r").unwrap_or(chunk);
        out.push(parse_part(chunk, depth + 1, count)?);
    }
    Some(out)
}

// ------------------------------------------------------------------------------------------ body encoders

fn decode_cte(body: &[u8], cte: &str) -> Option<Vec<u8>> {
    match cte {
        "base64" => {
            let clean: Vec<u8> = body.iter().copied().filter(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/')).collect();
            base64::engine::general_purpose::STANDARD_NO_PAD.decode(&clean).ok()
        }
        "quoted-printable" => Some(qp_decode(body)),
        "" | "7bit" | "8bit" | "binary" => Some(body.to_vec()),
        _ => None,
    }
}

fn qp_decode(b: &[u8]) -> Vec<u8> {
    let hex = |c: Option<&u8>| c.and_then(|&c| (c as char).to_digit(16)).map(|d| d as u8);
    let mut o = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'=' {
            if b.get(i + 1) == Some(&b'\r') && b.get(i + 2) == Some(&b'\n') {
                i += 3;
                continue;
            }
            if b.get(i + 1) == Some(&b'\n') {
                i += 2;
                continue;
            }
            if let (Some(h), Some(l)) = (hex(b.get(i + 1)), hex(b.get(i + 2))) {
                o.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        o.push(b[i]);
        i += 1;
    }
    o
}

/// Lines are at most 76 columns, a hard line break stays one, white space at the end of a
/// line is encoded.
fn qp_encode(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 8);
    let mut col = 0;
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if b == b'\r' && data.get(i + 1) == Some(&b'\n') {
            out.extend_from_slice(b"\r\n");
            col = 0;
            i += 2;
            continue;
        }
        let eol_next = i + 1 == data.len() || (data[i + 1] == b'\r' && data.get(i + 2) == Some(&b'\n'));
        let encode = match b {
            b'=' => true,
            33..=126 => false,
            b' ' | b'\t' => eol_next,
            _ => true,
        };
        let w = if encode { 3 } else { 1 };
        if col + w > 75 {
            out.extend_from_slice(b"=\r\n");
            col = 0;
        }
        if encode {
            out.extend_from_slice(format!("={b:02X}").as_bytes());
        } else {
            out.push(b);
        }
        col += w;
        i += 1;
    }
    out
}

fn b64_encode(data: &[u8]) -> Vec<u8> {
    let s = base64::engine::general_purpose::STANDARD.encode(data);
    let mut out = Vec::with_capacity(s.len() + s.len() / 38 + 2);
    for c in s.as_bytes().chunks(76) {
        out.extend_from_slice(c);
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// Line breaks of a text body as CRLF.
fn crlf(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 40);
    for (i, &b) in data.iter().enumerate() {
        if b == b'\n' && (i == 0 || data[i - 1] != b'\r') {
            out.push(b'\r');
        }
        out.push(b);
    }
    out
}

/// Whether the transfer encoding of a body in this charset is base64 (`true`) or quoted-printable.
// The 7 bit charsets (us-ascii, iso-2022-*, utf-7) take the byte
// encoder of `ByteEncoderTypeFor7BitCharsets`, which defaults to `UseQP`.
fn base64_for(charset: &str, html: bool) -> bool {
    match charset {
        "utf-8" | "euc-jp" | "euc-kr" | "euc-cn" | "hz-gb-2312" | "x-euc-jp" | "x-euc-cn" => true,
        // 932, 936, 949, 950: base64 unless the part is HTML.
        "shift_jis" | "ms932" | "windows-31j" | "x-sjis" | "gb2312" | "gbk" | "ks_c_5601-1987" | "big5" => !html,
        _ => false,
    }
}

// ------------------------------------------------------------------------------------------ header writers

fn is_atext(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-/=?^_`{|}~".contains(c)
}

fn plain(s: &str) -> bool {
    s.bytes().all(|b| (0x20..0x7f).contains(&b))
}

/// Folds `tokens` (never broken inside) after `Name:` at 76 columns; continuation lines start with a tab.
fn fold(name: &str, tokens: &[String]) -> String {
    let mut out = format!("{name}:");
    let mut col = out.len();
    for (i, t) in tokens.iter().enumerate() {
        if i > 0 && col + 1 + t.len() > FOLD {
            out.push_str("\r\n\t");
            col = 1;
        } else {
            out.push(' ');
            col += 1;
        }
        out.push_str(t);
        col += t.len();
    }
    out.push_str("\r\n");
    out
}

/// RFC 2047 encoded words of a text, UTF-8 and base64 ("B"), each at most 75 characters.
fn encoded_words(s: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if cur.len() + c.len_utf8() > 45 {
            chunks.push(std::mem::take(&mut cur));
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks.into_iter().map(|w| format!("=?utf-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(w.as_bytes()))).collect()
}

/// An unstructured header (Subject, Thread-Topic, ...).
fn text_header(name: &str, value: &str) -> String {
    let value: String = value.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
    let toks: Vec<String> = if plain(&value) { value.split(' ').filter(|w| !w.is_empty()).map(str::to_owned).collect() } else { encoded_words(&value) };
    fold(name, &toks)
}

/// A header whose value is kept, folded at white space.
fn words(name: &str, value: &str) -> String {
    let toks: Vec<String> = value.split_whitespace().map(str::to_owned).collect();
    fold(name, &toks)
}

/// The display name of a mailbox: atoms, a quoted string, or encoded words.
fn phrase(name: &str) -> Vec<String> {
    let name: String = name.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
    let name = name.trim();
    if name.is_empty() {
        return vec![];
    }
    if !plain(name) {
        return encoded_words(name);
    }
    if name.split(' ').all(|w| !w.is_empty() && w.chars().all(is_atext)) {
        return name.split(' ').map(str::to_owned).collect();
    }
    vec![format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))]
}

type Mailbox = (Option<String>, String);

fn address_header(name: &str, list: &[Mailbox]) -> String {
    if list.is_empty() {
        return String::new();
    }
    let mut toks: Vec<String> = Vec::new();
    for (i, m) in list.iter().enumerate() {
        let mut t = m.0.as_deref().map(phrase).unwrap_or_default();
        if t.is_empty() {
            t.push(m.1.clone());
        } else {
            t.push(format!("<{}>", m.1));
        }
        if i + 1 < list.len()
            && let Some(l) = t.last_mut()
        {
            l.push(',');
        }
        toks.extend(t);
    }
    fold(name, &toks)
}

/// The mailboxes of an address header, with the display name the directory has for those that resolve.
fn mailboxes(list: Option<mail_parser::AddressList<'_>>, ctx: &Ctx) -> Vec<Mailbox> {
    let Some(list) = list else { return vec![] };
    list.mailboxes()
        .filter_map(|m| {
            let addr = m.address()?.trim().to_owned();
            if addr.is_empty() || !plain(&addr) {
                return None;
            }
            // A resolved participant gets the display name of its directory object.
            let name = (ctx.display_name)(&addr).or_else(|| m.name().map(str::to_owned)).filter(|n| !n.trim().is_empty());
            Some((name, addr))
        })
        .collect()
}

fn rfc2822(v: &str) -> String {
    match chrono::DateTime::parse_from_rfc2822(v.trim()) {
        Ok(d) => d.format("%a, %-d %b %Y %H:%M:%S %z").to_string(),
        Err(_) => v.trim().to_owned(),
    }
}

/// A new `Thread-Index`: a reserved byte, the first five bytes of the FILETIME, a GUID.
fn thread_index() -> String {
    const UNIX_TO_FILETIME: u64 = 116_444_736_000_000_000;
    let now = chrono::Utc::now();
    let ft = UNIX_TO_FILETIME + now.timestamp().max(0) as u64 * 10_000_000 + u64::from(now.timestamp_subsec_nanos()) / 100;
    let mut b = vec![1u8];
    b.extend_from_slice(&ft.to_be_bytes()[..5]);
    b.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    base64::engine::general_purpose::STANDARD.encode(b)
}

/// Headers the converter writes itself or never carries over, so the client's copy is not written again.
const RESERVED: &[&str] = &[
    "acceptlanguage", "bcc", "cc", "content-base", "content-class", "content-description", "content-disposition", "content-id",
    "content-location", "content-md5", "content-transfer-encoding", "content-type", "date", "expires", "expiry-date", "from",
    "importance", "in-reply-to", "keywords", "list-help", "list-subscribe", "list-unsubscribe", "message-id", "mime-version",
    "priority", "received", "references", "reply-to", "resent-bcc", "resent-cc", "resent-date", "resent-message-id",
    "resent-reply-to", "resent-sender", "resent-to", "sender", "sensitivity", "subject", "thread-index", "thread-topic", "to",
    "x-auto-response-suppress", "x-list-help", "x-list-subscribe", "x-list-unsubscribe", "x-ms-has-attach", "x-msmail-priority",
    "x-ms-tnef-correlator", "x-priority", "x-mimeole", "x-microsoft-classified", "x-microsoft-classification",
    "x-microsoft-classdesc", "x-microsoft-classid", "x-payload-provider-guid", "x-payload-class", "x-callingtelephonenumber",
    "x-voicemessageduration", "x-voicemessagesendername", "x-faxnumberofpages", "x-attachmentorder", "x-callid",
    "x-ms-journal-report", "x-message-flag", "accept-language", "x-accept-language", "x-ms-exchange-applicationflags",
    "x-ms-exchange-messagesentrepresentingtype", "return-path", "return-receipt-to", "disposition-notification-to",
];

/// Header namespaces only this organization's servers may write (the header firewall).
const FIREWALLED: &[&str] = &["x-ms-exchange-organization-", "x-ms-exchange-forest-", "x-ms-exchange-crosspremises-"];

fn carried(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    !RESERVED.contains(&l.as_str())
        && !FIREWALLED.iter().any(|p| l.starts_with(p))
        && !l.starts_with("content-")
        && name.bytes().all(|b| (b'!'..=b'~').contains(&b))
}

// ------------------------------------------------------------------------------------------ the converter

fn is_attachment(p: &Part) -> bool {
    let (ty, ct) = ct_of(&p.hdrs);
    let disp = find(&p.hdrs, "content-disposition").map(|h| parse_ct(&h.value)).unwrap_or_default();
    if disp.0 == "attachment" {
        return true;
    }
    let named = param(&ct, "name").is_some() || param(&disp.1, "filename").is_some();
    named && !ty.starts_with("text/") && disp.0 != "inline" && find(&p.hdrs, "content-id").is_none()
}

fn has_attachment(p: &Part) -> bool {
    match &p.kind {
        Kind::Multi(children) => children.iter().any(has_attachment),
        _ => is_attachment(p),
    }
}

/// A Content-Type style header. A multipart's parameters go one per line, as Exchange folds them.
fn param_header(name: &str, ty: &str, params: &[(String, String)], multi: bool) -> String {
    const ALWAYS_QUOTED: &[&str] = &["charset", "boundary", "name", "filename"];
    let ps: Vec<String> = params
        .iter()
        .map(|(n, v)| {
            let token = !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`{|}~".contains(&b));
            if token && !ALWAYS_QUOTED.contains(&n.as_str()) { format!("{n}={v}") } else { format!("{n}=\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"")) }
        })
        .collect();
    let one = format!("{name}: {ty}{}", ps.iter().map(|p| format!("; {p}")).collect::<String>());
    if !multi && one.len() <= FOLD {
        return format!("{one}\r\n");
    }
    let mut s = format!("{name}: {ty}");
    for p in &ps {
        s.push_str(";\r\n\t");
        s.push_str(p);
    }
    s.push_str("\r\n");
    s
}

fn multipart_sub(p: &Part) -> String {
    ct_of(&p.hdrs).0.trim_start_matches("multipart/").to_owned()
}

struct Writer {
    suffix: String,
    index: HashMap<*const Part, usize>,
}

fn walk(p: &Part, next: &mut usize, idx: &mut HashMap<*const Part, usize>) {
    idx.insert(p as *const Part, *next);
    *next += 1;
    if let Kind::Multi(children) = &p.kind {
        for c in children {
            walk(c, next, idx);
        }
    }
}

impl Writer {
    fn boundary(&self, p: &Part) -> String {
        format!("_{:03}_{}_", self.index.get(&(p as *const Part)).copied().unwrap_or(0), self.suffix)
    }

    fn number(&mut self, root: &Part) {
        let mut next = 0usize;
        let mut chain: Vec<&Part> = Vec::new();
        let mut body = root;
        while let Kind::Multi(children) = &body.kind {
            if !matches!(multipart_sub(body).as_str(), "mixed" | "related") || children.is_empty() {
                break;
            }
            chain.push(body);
            body = &children[0];
        }
        walk(body, &mut next, &mut self.index);
        for c in chain.iter().rev() {
            if let Kind::Multi(children) = &c.kind {
                for x in children.iter().skip(1) {
                    walk(x, &mut next, &mut self.index);
                }
            }
        }
        for c in chain.iter().rev() {
            self.index.insert(*c as *const Part, next);
            next += 1;
        }
    }

    /// The content headers and the body of `p`, as the converter writes them. `top` is the message itself,
    /// which also gets the MIME-Version.
    fn part(&self, out: &mut Vec<u8>, p: &Part, top: bool) {
        match &p.kind {
            Kind::Verbatim => self.verbatim(out, p, top),
            Kind::Multi(children) => {
                let (ty, ps) = ct_of(&p.hdrs);
                let b = self.boundary(p);
                let mut params = vec![("boundary".to_owned(), b.clone())];
                params.extend(ps.into_iter().filter(|(n, _)| n != "boundary"));
                out.extend_from_slice(param_header("Content-Type", &ty, &params, true).as_bytes());
                if top {
                    out.extend_from_slice(b"MIME-Version: 1.0\r\n");
                }
                out.extend_from_slice(b"\r\n");
                for c in children {
                    out.extend_from_slice(format!("--{b}\r\n").as_bytes());
                    self.part(out, c, false);
                    out.extend_from_slice(b"\r\n");
                }
                out.extend_from_slice(format!("--{b}--\r\n").as_bytes());
            }
            Kind::Leaf => self.leaf(out, p, top),
        }
    }

    fn verbatim(&self, out: &mut Vec<u8>, p: &Part, top: bool) {
        for h in p.hdrs.iter().filter(|h| !top || h.name.to_ascii_lowercase().starts_with("content-")) {
            out.extend_from_slice(&h.raw);
            if !h.raw.ends_with(b"\n") {
                out.extend_from_slice(b"\r\n");
            }
        }
        if top {
            out.extend_from_slice(b"MIME-Version: 1.0\r\n");
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&p.body);
    }

    fn leaf(&self, out: &mut Vec<u8>, p: &Part, top: bool) {
        let (ct_ty, ct_params) = ct_of(&p.hdrs);
        let ty = if ct_ty.contains('/') { ct_ty } else { "text/plain".to_owned() };
        let cte = find(&p.hdrs, "content-transfer-encoding").map(|h| h.value.trim().to_ascii_lowercase()).unwrap_or_default();
        let attached = find(&p.hdrs, "content-disposition").is_some_and(|d| parse_ct(&d.value).0 == "attachment");
        let text = matches!(ty.as_str(), "text/plain" | "text/html" | "text/calendar" | "text/enriched") && !attached;
        // A body that does not decode (an encoding we do not know, damaged base64) stays as the client wrote it.
        let Some(decoded) = decode_cte(&p.body, &cte) else { return self.verbatim(out, p, top) };
        let mut params = ct_params.clone();
        let (new_cte, body) = if text {
            let d = crlf(&decoded);
            let declared = param(&ct_params, "charset").map(|c| c.trim().to_ascii_lowercase()).unwrap_or_default();
            // The charset of the item (InternetCpid) is kept; text that does not fit it is utf-8.
            let ascii = d.is_ascii() && !d.contains(&0x1b);
            let charset = match declared.as_str() {
                "" | "us-ascii" if ascii => "us-ascii".to_owned(),
                "" | "us-ascii" => if std::str::from_utf8(&d).is_ok() { "utf-8" } else { "windows-1252" }.to_owned(),
                other => other.to_owned(),
            };
            params.retain(|(n, _)| n != "charset");
            params.insert(0, ("charset".to_owned(), charset.clone()));
            if base64_for(&charset, ty == "text/html") { ("base64", b64_encode(&d)) } else { ("quoted-printable", qp_encode(&d)) }
        } else {
            ("base64", b64_encode(&decoded))
        };
        out.extend_from_slice(param_header("Content-Type", &ty, &params, false).as_bytes());
        for n in ["Content-Description", "Content-Disposition", "Content-ID", "Content-Location"] {
            if let Some(h) = find(&p.hdrs, n) {
                out.extend_from_slice(words(n, &h.value).as_bytes());
            }
        }
        out.extend_from_slice(format!("Content-Transfer-Encoding: {new_cte}\r\n").as_bytes());
        if top {
            out.extend_from_slice(b"MIME-Version: 1.0\r\n");
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(&body);
    }
}

/// The From and the Sender of a submitted message as the store's converter takes them: of each header the last one,
/// and of that its first mailbox. Read with the parser [`render`] uses, so what is judged is what is written.
pub(crate) fn originators(raw: &[u8]) -> (Option<Mailbox>, Option<Mailbox>) {
    let (head, _) = split_head(raw);
    let head = [head, b"\r\n"].concat();
    let Some(msg) = mail_parser::MessageParser::new().parse_headers(&head) else { return (None, None) };
    let first = |list: Option<mail_parser::AddressList<'_>>| {
        list?.mailboxes().find_map(|m| {
            let addr = m.address()?.trim().to_owned();
            (!addr.is_empty() && plain(&addr)).then(|| (m.name().map(str::to_owned), addr))
        })
    };
    (first(msg.from()), first(msg.sender()))
}

/// `raw` with `who` as its one From header and no Sender header.
pub(crate) fn with_originator(raw: &[u8], who: &Mailbox) -> Vec<u8> {
    let mut out = address_header("From", std::slice::from_ref(who)).into_bytes();
    out.extend_from_slice(&mime::remove_header(&mime::remove_header(raw, "from"), "sender"));
    out
}

/// ActiveSync `SendMail`, `SmartReply` and `SmartForward`: the From of the client's MIME is dropped when the message
/// has a Sender header, and the Sender is who the message is from (and is checked for the right to send as it).
// Lab (2026-12-24):
// From another user + Sender self goes out as self; From self + Sender another user is refused (SendAsDeniedException).
pub fn sender_as_from(raw: &[u8]) -> Vec<u8> {
    match originators(raw).1 {
        Some(sender) => with_originator(raw, &sender),
        None => raw.to_vec(),
    }
}

/// Regenerates the MIME of a message a mailbox client submitted.
///
/// A Bcc header of `raw` is written after Cc (the converted item keeps its Bcc recipients); a caller that relays
/// the result removes it. When it cannot be parsed within the limits the
/// bytes are returned as they are.
pub fn render(raw: &[u8], ctx: &Ctx) -> Vec<u8> {
    render_inner(raw, ctx).unwrap_or_else(|| raw.to_vec())
}

fn render_inner(raw: &[u8], ctx: &Ctx) -> Option<Vec<u8>> {
    let mut count = 0;
    let root = parse_part(raw, 0, &mut count)?;
    let (head, _) = split_head(raw);
    let head = [head, b"\r\n"].concat();
    let msg = mail_parser::MessageParser::new().parse_headers(&head)?;
    let h = &root.hdrs;
    let mut out = String::new();

    let from = mailboxes(msg.from(), ctx);
    let sender = mailboxes(msg.sender(), ctx);
    out.push_str(&address_header("From", &from));
    out.push_str(&address_header("To", &mailboxes(msg.to(), ctx)));
    out.push_str(&address_header("Cc", &mailboxes(msg.cc(), ctx)));
    out.push_str(&address_header("Bcc", &mailboxes(msg.bcc(), ctx)));
    // Exchange writes the Subject whenever the item has one, and an empty one otherwise.
    let subject = msg.subject().unwrap_or("").to_owned();
    out.push_str(&if subject.is_empty() { "Subject:\r\n".to_owned() } else { text_header("Subject", &subject) });
    let topic = find(h, "thread-topic").map(|x| x.value.clone()).unwrap_or_else(|| mail_parser::thread_name(&subject).to_owned());
    if !topic.is_empty() {
        out.push_str(&text_header("Thread-Topic", &topic));
    }
    let tindex = match &ctx.conversation_index {
        Some(index) => base64::engine::general_purpose::STANDARD.encode(index),
        None => find(h, "thread-index").map(|x| x.value.clone()).unwrap_or_else(thread_index),
    };
    out.push_str(&words("Thread-Index", &tindex));
    let importance = find(h, "importance").map(|x| x.value.to_ascii_lowercase()).or_else(|| match find(h, "x-priority")?.value.trim().chars().next()? {
        '1' | '2' => Some("high".to_owned()),
        '4' | '5' => Some("low".to_owned()),
        _ => None,
    });
    match importance.as_deref() {
        Some("high") => out.push_str("Importance: high\r\nX-Priority: 1\r\n"),
        Some("low") => out.push_str("Importance: low\r\nX-Priority: 5\r\n"),
        _ => {}
    }
    if let Some(d) = find(h, "disposition-notification-to") {
        let who = mime::addresses_in(&d.value).into_iter().next().map(|a| ((ctx.display_name)(&a), a)).or_else(|| from.first().cloned());
        if let Some(w) = who {
            out.push_str(&address_header("Disposition-Notification-To", &[w]));
        }
    }
    if find(h, "return-receipt-to").is_some()
        && let Some(f) = from.first()
    {
        out.push_str(&format!("Return-Receipt-To: {}\r\n", f.1));
    }
    out.push_str(&address_header("Sender", &sender));
    if ctx.representing != 0 {
        out.push_str(&format!("X-MS-Exchange-MessageSentRepresentingType: {}\r\n", ctx.representing));
    }
    if let Some(s) = find(h, "sensitivity").map(|x| x.value.to_ascii_lowercase()).filter(|s| matches!(s.as_str(), "personal" | "private" | "company-confidential")) {
        out.push_str(&format!("Sensitivity: {s}\r\n"));
    }
    if let Some(c) = find(h, "content-class") {
        out.push_str(&words("Content-class", &c.value));
    }
    if let Some(d) = find(h, "date") {
        out.push_str(&format!("Date: {}\r\n", rfc2822(&d.value)));
    }
    // The store gives a submitted item `<32 hex digits@domain of the sender>`.
    let message_id = find(h, "message-id")
        .map(|x| x.value.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| format!("<{}@{}>", uuid::Uuid::new_v4().simple(), ctx.sender_domain));
    out.push_str(&words("Message-ID", &message_id));
    for n in ["References", "Keywords", "List-Help", "List-Subscribe", "List-Unsubscribe", "In-Reply-To"] {
        if let Some(x) = find(h, n) {
            out.push_str(&words(n, &x.value));
        }
    }
    out.push_str(&address_header("Reply-To", &mailboxes(msg.reply_to(), ctx)));
    match find(h, "accept-language").or_else(|| find(h, "x-accept-language")) {
        Some(x) => out.push_str(&words("Accept-Language", &x.value)),
        None => out.push_str(&words("Accept-Language", &accept_language(&ctx.languages))),
    }
    if let Some(x) = find(h, "content-language") {
        out.push_str(&words("Content-Language", &x.value));
    }
    for x in h.iter().filter(|x| carried(&x.name)) {
        let value: String = x.value.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
        if plain(&value) {
            out.push_str(&words(&x.name, &value));
        }
    }
    out.push_str(&format!("X-MS-Has-Attach:{}\r\n", if has_attachment(&root) { " yes" } else { "" }));
    if let Some(x) = find(h, "x-auto-response-suppress") {
        out.push_str(&words("X-Auto-Response-Suppress", &x.value));
    }
    out.push_str("X-MS-TNEF-Correlator:\r\n");

    let suffix: String = message_id.chars().filter(|c| c.is_alphanumeric()).take(55).collect();
    let suffix = if suffix.is_empty() { uuid::Uuid::new_v4().to_string() } else { suffix };
    let mut w = Writer { suffix, index: HashMap::new() };
    w.number(&root);
    let mut bytes = out.into_bytes();
    w.part(&mut bytes, &root, true);
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx<'a>(names: &'a (dyn Fn(&str) -> Option<String> + Sync)) -> Ctx<'a> {
        Ctx { display_name: names, sender_domain: "example.test", representing: 0, conversation_index: None, languages: vec![] }
    }

    fn render_str(raw: &str) -> String {
        let names = |a: &str| (a == "alice@example.test").then(|| "Alice Example".to_owned());
        String::from_utf8(render(raw.as_bytes(), &ctx(&names))).unwrap()
    }

    #[test]
    fn accept_language_is_the_mailbox_cultures() {
        let names = |_: &str| None;
        let raw = "From: a@example.test\r\nTo: b@example.test\r\nSubject: x\r\n\r\nhi\r\n";
        let mut c = ctx(&names);
        // No culture on the mailbox: the product default.
        let out = String::from_utf8(render(raw.as_bytes(), &c)).unwrap();
        assert!(out.contains("\r\nAccept-Language: en-US\r\n"), "{out}");
        c.languages = vec!["de-DE".into(), "en-US".into()];
        let out = String::from_utf8(render(raw.as_bytes(), &c)).unwrap();
        assert!(out.contains("\r\nAccept-Language: de-DE, en-US\r\n"), "{out}");
        // The client's own header wins.
        let with = "Accept-Language: fr-FR\r\n".to_owned() + raw;
        let out = String::from_utf8(render(with.as_bytes(), &c)).unwrap();
        assert!(out.contains("\r\nAccept-Language: fr-FR\r\n") && !out.contains("de-DE"), "{out}");
    }

    #[test]
    fn qp_lines_and_trailing_space() {
        let e = String::from_utf8(qp_encode(b"a = b \r\nx\xC3\xA9\r\n")).unwrap();
        assert_eq!(e, "a =3D b=20\r\nx=C3=A9\r\n");
        let long = "x".repeat(200);
        let e = String::from_utf8(qp_encode(long.as_bytes())).unwrap();
        assert!(e.split("\r\n").all(|l| l.len() <= 76), "{e}");
        assert_eq!(qp_decode(e.as_bytes()), long.as_bytes());
    }

    #[test]
    fn from_gets_the_directory_name_and_ascii_text_is_quoted_printable() {
        let out = render_str("From: alice@example.test\r\nTo: far@remote.test\r\nSubject: hi\r\nMessage-ID: <m@x>\r\n\r\nhello\r\n");
        assert!(out.starts_with("From: Alice Example <alice@example.test>\r\nTo: far@remote.test\r\nSubject: hi\r\n"), "{out}");
        assert!(out.contains("Thread-Topic: hi\r\nThread-Index: "), "{out}");
        assert!(out.contains("Message-ID: <m@x>\r\nAccept-Language: en-US\r\nX-MS-Has-Attach:\r\nX-MS-TNEF-Correlator:\r\nContent-Type: text/plain; charset=\"us-ascii\"\r\nContent-Transfer-Encoding: quoted-printable\r\nMIME-Version: 1.0\r\n\r\nhello\r\n"), "{out}");
    }

    #[test]
    fn base64_ascii_text_becomes_quoted_printable_and_utf8_stays_base64() {
        let out = render_str("From: a@x.test\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\naGVsbG8gd29ybGQ=\r\n");
        assert!(out.contains("charset=\"utf-8\"\r\nContent-Transfer-Encoding: base64\r\n"), "{out}");
        let out = render_str("From: a@x.test\r\nContent-Type: text/plain; charset=us-ascii\r\nContent-Transfer-Encoding: base64\r\n\r\naGVsbG8gd29ybGQ=\r\n");
        assert!(out.contains("charset=\"us-ascii\"\r\nContent-Transfer-Encoding: quoted-printable\r\nMIME-Version: 1.0\r\n\r\nhello world"), "{out}");
        let out = render_str("From: a@x.test\r\nContent-Type: text/plain; charset=iso-8859-1\r\nContent-Transfer-Encoding: 8bit\r\n\r\ncaf\u{e9}\r\n");
        assert!(out.contains("charset=\"iso-8859-1\"\r\nContent-Transfer-Encoding: quoted-printable\r\nMIME-Version: 1.0\r\n\r\ncaf=C3=A9"), "{out}");
    }

    #[test]
    fn multipart_boundaries_follow_the_message_id_and_attachments_are_base64() {
        let raw = "From: a@x.test\r\nSubject: s\r\nMessage-ID: <abc.12@x.test>\r\nContent-Type: multipart/mixed; boundary=\"B1\"\r\n\r\n--B1\r\n\
                   Content-Type: multipart/alternative; boundary=\"B2\"\r\n\r\n--B2\r\nContent-Type: text/plain\r\n\r\nplain\r\n--B2\r\nContent-Type: text/html\r\n\r\n<p>html</p>\r\n--B2--\r\n\
                   --B1\r\nContent-Type: application/pdf; name=a.pdf\r\nContent-Disposition: attachment; filename=a.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERg==\r\n--B1--\r\n";
        let out = render_str(raw);
        assert!(out.contains("X-MS-Has-Attach: yes\r\n"), "{out}");
        // Alternative 0 with its parts 1 and 2, the attachment 3, the mixed container 4.
        assert!(out.contains("Content-Type: multipart/mixed;\r\n\tboundary=\"_004_abc12xtest_\"\r\n"), "{out}");
        assert!(out.contains("Content-Type: multipart/alternative;\r\n\tboundary=\"_000_abc12xtest_\"\r\n"), "{out}");
        assert!(out.contains("--_004_abc12xtest_--\r\n"), "{out}");
        assert!(out.contains("Content-Type: application/pdf; name=\"a.pdf\"\r\n"), "{out}");
        assert!(out.contains("Content-Transfer-Encoding: base64\r\n\r\nJVBERg==\r\n"), "{out}");
        assert!(!out.contains("--B1") && !out.contains("--B2") && !out.contains("\"B1\"") && !out.contains("\"B2\""), "{out}");
    }

    #[test]
    fn internal_headers_and_received_are_dropped_other_headers_kept() {
        let out = render_str(
            "Received: from x\r\nX-MS-Exchange-Organization-AuthAs: Internal\r\nX-Mailer: Foo 1\r\nFrom: a@x.test\r\nReturn-Path: <a@x.test>\r\nImportance: High\r\n\r\nx\r\n",
        );
        assert!(!out.contains("Received") && !out.contains("Organization") && !out.contains("Return-Path"), "{out}");
        assert!(out.contains("X-Mailer: Foo 1\r\n") && out.contains("Importance: high\r\nX-Priority: 1\r\n"), "{out}");
    }

    #[test]
    fn non_ascii_names_and_subjects_are_encoded_words() {
        let out = render_str("From: =?utf-8?B?w4RybmU=?= <a@x.test>\r\nSubject: =?iso-8859-1?Q?caf=E9?=\r\n\r\nx\r\n");
        assert!(out.contains("From: =?utf-8?B?w4RybmU=?= <a@x.test>\r\n"), "{out}");
        assert!(out.contains("Subject: =?utf-8?B?Y2Fmw6k=?=\r\n"), "{out}");
    }

    #[test]
    fn signed_and_embedded_parts_are_not_touched_and_garbage_does_not_panic() {
        let raw = "From: a@x.test\r\nContent-Type: multipart/signed; boundary=\"S\"; protocol=\"application/pkcs7-signature\"\r\n\r\n--S\r\nContent-Type: text/plain\r\nContent-Transfer-Encoding: 7bit\r\n\r\nsigned\r\n--S\r\nContent-Type: application/pkcs7-signature\r\n\r\nxx\r\n--S--\r\n";
        let out = render_str(raw);
        assert!(out.contains("Content-Type: multipart/signed; boundary=\"S\"; protocol=\"application/pkcs7-signature\"\r\nMIME-Version: 1.0\r\n\r\n--S\r\nContent-Type: text/plain\r\nContent-Transfer-Encoding: 7bit\r\n\r\nsigned\r\n"), "{out}");
        let names = |_: &str| None;
        for junk in [&b""[..], b"\xff\xfe", b"Content-Type: multipart/mixed; boundary=\"x\"\r\n\r\n--x\r\n", b"From: a@b\r\nContent-Type: multipart/mixed\r\n\r\nbody"] {
            let _ = render(junk, &ctx(&names));
        }
    }
}
