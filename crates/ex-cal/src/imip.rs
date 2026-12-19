//! iMIP (RFC 6047): iTIP messages carried by mail.
//!
//! [`build`] makes the MIME message for an [`itip::Message`] (multipart/alternative with text/plain, text/html and
//! `text/calendar; method=...`, the shape Outlook, Gmail and Apple Mail all accept and render as an invitation);
//! [`extract`] finds the calendar parts of an incoming message, whatever the nesting and transfer encoding, so the
//! caller can hand them to [`itip::process`].
//!
//! Gap: Outlook "rich text" mail carries the invitation in `winmail.dat` (TNEF, MS-OXTNEF). [`Extracted::tnef`]
//! flags such messages; decoding them is not implemented (Exchange itself sends iCalendar to Internet recipients).
//! The sender of the carrying message is not authenticated here: pass the verified `From` (or the envelope sender
//! checked by the SMTP layer) as [`itip::ProcessContext::sender`].

use crate::error::{Error, Result};
use crate::ical::{Calendar, Method};
use crate::itip::Message;
use base64::Engine as _;
use chrono::{DateTime, Utc};

/// Largest message, part count and nesting [`extract`] accepts.
pub const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_PARTS: usize = 500;
const MAX_DEPTH: usize = 12;

// ------------------------------------------------------------------------------------- building

/// Where and how a message is built.
#[derive(Debug, Clone)]
pub struct MimeOptions {
    /// `Date:` header.
    pub date: DateTime<Utc>,
    /// `Message-ID:` header including the angle brackets; generated from the domain of `From` when `None`.
    pub message_id: Option<String>,
    /// Boundary string; generated when `None`.
    pub boundary: Option<String>,
    /// Display name for the `From` header.
    pub from_name: Option<String>,
    /// Plain-text body; a description of the meeting is generated when `None`.
    pub text: Option<String>,
    /// HTML body; generated from the generated description when both are `None`, left out when only `text` is given.
    pub html: Option<String>,
    /// Also attach the calendar as `invite.ics` (multipart/mixed around the alternative), which some clients
    /// (older Outlook, Apple Mail on some versions) want for the "Add to calendar" button.
    pub attach_ics: bool,
    /// `In-Reply-To` for replies.
    pub in_reply_to: Option<String>,
}

impl MimeOptions {
    pub fn new(date: DateTime<Utc>) -> Self {
        MimeOptions { date, message_id: None, boundary: None, from_name: None, text: None, html: None, attach_ics: false, in_reply_to: None }
    }
}

fn html_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            _ => o.push(c),
        }
    }
    o
}

/// Strips CR, LF and other control characters (header injection) from a value that goes into a header.
fn header_safe(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_owned()
}

/// RFC 2047 encoded-word(s) for non-ASCII header text (UTF-8, B encoding, split to stay under 75 characters).
pub fn encode_header_text(s: &str) -> String {
    let s = header_safe(s);
    if s.is_ascii() {
        return s;
    }
    let mut words = vec![];
    let mut cur = String::new();
    for c in s.chars() {
        if cur.len() + c.len_utf8() > 30 {
            words.push(std::mem::take(&mut cur));
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words.iter().map(|w| format!("=?UTF-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(w))).collect::<Vec<_>>().join("\r\n ")
}

fn address_header(name: Option<&str>, addr: &str) -> String {
    let addr = header_safe(addr);
    match name.map(header_safe).filter(|n| !n.is_empty()) {
        Some(n) => {
            let enc = encode_header_text(&n);
            if enc.is_ascii() && !enc.contains("=?") {
                format!("\"{}\" <{addr}>", enc.replace('\\', "\\\\").replace('"', "\\\""))
            } else {
                format!("{enc} <{addr}>")
            }
        }
        None => format!("<{addr}>"),
    }
}

/// Quoted-printable (RFC 2045) of text with CRLF line ends.
pub fn encode_qp(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    let norm = text.replace("\r\n", "\n");
    let mut lines = norm.split('\n').peekable();
    while let Some(line) = lines.next() {
        let mut col = 0usize;
        let bytes = line.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            let last = i + 1 == bytes.len();
            let lit = (b == b'\t' || b == b' ') && !last || (33..=126).contains(&b) && b != b'=';
            let piece = if lit { (b as char).to_string() } else { format!("={b:02X}") };
            if col + piece.len() > if last { 76 } else { 75 } {
                out.push_str("=\r\n");
                col = 0;
            }
            out.push_str(&piece);
            col += piece.len();
        }
        if lines.peek().is_some() {
            out.push_str("\r\n");
        }
    }
    out
}

fn base64_lines(data: &[u8]) -> String {
    let b = base64::engine::general_purpose::STANDARD.encode(data);
    b.as_bytes().chunks(76).map(|c| std::str::from_utf8(c).unwrap_or("")).collect::<Vec<_>>().join("\r\n")
}

fn text_part(content_type: &str, body: &str) -> String {
    let body = body.replace("\r\n", "\n").replace('\n', "\r\n");
    if body.is_ascii() && body.lines().all(|l| l.len() <= 900) {
        format!("Content-Type: {content_type}; charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\n{body}")
    } else {
        format!("Content-Type: {content_type}; charset=UTF-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n{}", encode_qp(&body))
    }
}

/// Plain-text description of a meeting message (English; callers can pass their own via [`MimeOptions::text`]).
pub fn describe(msg: &Message) -> String {
    let p = &msg.props;
    let mut t = String::new();
    let headline = match msg.method {
        Method::Request => "You have been invited to a meeting.",
        Method::Cancel => "This meeting has been canceled.",
        Method::Reply => "A response to your meeting request.",
        Method::Counter => "A new time has been proposed for your meeting.",
        Method::DeclineCounter => "The proposed new time was declined.",
        _ => "Calendar message.",
    };
    t.push_str(headline);
    t.push_str("\r\n\r\n");
    t.push_str(&format!("Subject: {}\r\n", header_safe(&msg.subject)));
    if let (Some(s), Some(e)) = (p.start_whole, p.end_whole) {
        t.push_str(&format!("When: {} to {} (UTC){}\r\n", s.format("%Y-%m-%d %H:%M"), e.format("%Y-%m-%d %H:%M"), if p.is_recurring { ", recurring" } else { "" }));
    }
    if !p.location.is_empty() {
        t.push_str(&format!("Where: {}\r\n", header_safe(&p.location)));
    }
    t.push_str(&format!("From: {}\r\n", msg.from));
    t
}

fn random_token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn domain_of(addr: &str) -> &str {
    addr.rsplit_once('@').map_or("localhost", |(_, d)| d)
}

/// The complete RFC 5322 message for an iTIP message, CRLF line ends.
pub fn build(msg: &Message, opts: &MimeOptions) -> Result<String> {
    if msg.to.is_empty() || msg.from.is_empty() {
        return Err(Error::invalid("message needs sender and recipients"));
    }
    for a in msg.to.iter().chain(std::iter::once(&msg.from)) {
        if a.chars().any(|c| c.is_control() || c.is_whitespace() || c == '<' || c == '>' || c == ',') || !a.contains('@') {
            return Err(Error::invalid(format!("bad address {a:?}")));
        }
    }
    let method = msg.method.as_str();
    let ics = msg.calendar.to_text();
    let text = opts.text.clone().unwrap_or_else(|| describe(msg));
    // A meeting message keeps the body of the calendar item in its own format (`CopyBodyWithPrefixToMeetingMessage`):
    // a plain-text body stays text, there is no HTML rendition of it. Only the generated description gets one.
    let html = match (&opts.html, &opts.text) {
        (Some(h), _) => Some(h.clone()),
        (None, Some(_)) => None,
        (None, None) => Some(format!("<html><body><pre style=\"font-family:sans-serif\">{}</pre></body></html>\r\n", html_escape(&text))),
    };
    let alt = format!("alt_{}", opts.boundary.clone().unwrap_or_else(random_token));
    let mixed = format!("mix_{}", random_token());
    let mut m = String::new();
    m.push_str(&format!("From: {}\r\n", address_header(opts.from_name.as_deref(), &msg.from)));
    m.push_str(&format!("To: {}\r\n", msg.to.iter().map(|a| address_header(None, a)).collect::<Vec<_>>().join(", ")));
    m.push_str(&format!("Subject: {}\r\n", encode_header_text(&msg.subject)));
    // The conversation topic of a response, cancellation or counter is the calendar item's subject, without the
    // prefix of the message subject (lab: `Subject: Accepted: x` has `Thread-Topic: x`).
    if msg.method != Method::Request {
        const PREFIXES: [&str; 5] = ["Accepted: ", "Declined: ", "Tentative: ", "Canceled: ", "New Time Proposed: "];
        let topic = PREFIXES.iter().find_map(|p| msg.subject.strip_prefix(p)).unwrap_or(&msg.subject);
        m.push_str(&format!("Thread-Topic: {}\r\n", encode_header_text(topic)));
    }
    m.push_str(&format!("Date: {}\r\n", opts.date.format("%a, %d %b %Y %H:%M:%S +0000")));
    let mid = opts.message_id.clone().map(|s| header_safe(&s)).unwrap_or_else(|| format!("<{}@{}>", random_token(), domain_of(&msg.from)));
    m.push_str(&format!("Message-ID: {mid}\r\n"));
    // The meeting message's own `Importance` (copied from the calendar item for requests and cancellations).
    match msg.props.importance {
        ex_pim::Importance::High => m.push_str("Importance: high\r\n"),
        ex_pim::Importance::Low => m.push_str("Importance: low\r\n"),
        ex_pim::Importance::Normal => {}
    }
    if let Some(r) = &opts.in_reply_to {
        m.push_str(&format!("In-Reply-To: {}\r\n", header_safe(r)));
    }
    m.push_str("MIME-Version: 1.0\r\nContent-Class: urn:content-classes:calendarmessage\r\n");
    if opts.attach_ics {
        m.push_str(&format!("Content-Type: multipart/mixed; boundary=\"{mixed}\"\r\n\r\n--{mixed}\r\n"));
    }
    m.push_str(&format!("Content-Type: multipart/alternative; boundary=\"{alt}\"\r\n\r\n"));
    m.push_str(&format!("--{alt}\r\n{}\r\n", text_part("text/plain", &text)));
    if let Some(html) = &html {
        m.push_str(&format!("--{alt}\r\n{}\r\n", text_part("text/html", html)));
    }
    m.push_str(&format!("--{alt}\r\n{}\r\n", text_part(&format!("text/calendar; method={method}; name=\"invite.ics\""), &ics).replace("; charset=UTF-8", "; charset=UTF-8\r\nContent-Disposition: inline")));
    m.push_str(&format!("--{alt}--\r\n"));
    if opts.attach_ics {
        m.push_str(&format!("\r\n--{mixed}\r\nContent-Type: application/ics; name=\"invite.ics\"\r\nContent-Disposition: attachment; filename=\"invite.ics\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n--{mixed}--\r\n", base64_lines(ics.as_bytes())));
    }
    Ok(m)
}

// ------------------------------------------------------------------------------------- parsing

/// One calendar object found in a message.
#[derive(Debug, Clone, PartialEq)]
pub struct CalendarPart {
    /// `method=` parameter of the content type.
    pub method: Option<String>,
    /// Decoded text.
    pub text: String,
    pub filename: Option<String>,
    /// Found as an attachment (`.ics`/`.vcs` file or `application/ics`), not as an alternative of the body.
    pub attachment: bool,
}

impl CalendarPart {
    /// Parses the text; the `method` of the content type fills a missing `METHOD`.
    pub fn calendar(&self) -> Result<Calendar> {
        let mut c = Calendar::parse(&self.text)?;
        if c.method.is_none()
            && let Some(m) = &self.method {
                c.method = Some(Method::parse(m));
            }
        Ok(c)
    }
}

/// What [`extract`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extracted {
    pub from: Option<String>,
    pub subject: Option<String>,
    pub message_id: Option<String>,
    pub parts: Vec<CalendarPart>,
    /// The message has a `winmail.dat` / `application/ms-tnef` part (not decoded; see module docs).
    pub tnef: bool,
    /// Parts or depth beyond the limits were skipped.
    pub truncated: bool,
}

impl Extracted {
    /// Calendar parts that parse, in message order, preferring body alternatives over attachments of the same
    /// content (an invite sent as both is processed once).
    pub fn calendars(&self) -> Vec<Calendar> {
        let body: Vec<&CalendarPart> = self.parts.iter().filter(|p| !p.attachment).collect();
        let pick: Vec<&CalendarPart> = if body.is_empty() { self.parts.iter().collect() } else { body };
        pick.into_iter().filter_map(|p| p.calendar().ok()).collect()
    }
}

#[derive(Debug, Default)]
struct Headers(Vec<(String, String)>);

impl Headers {
    fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

fn split_head_body(raw: &[u8]) -> (&[u8], &[u8]) {
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\n' {
            if raw.get(i + 1) == Some(&b'\n') {
                return (&raw[..i], &raw[i + 2..]);
            }
            if raw.get(i + 1) == Some(&b'\r') && raw.get(i + 2) == Some(&b'\n') {
                return (&raw[..i], &raw[i + 3..]);
            }
        }
        i += 1;
    }
    (raw, &[])
}

fn parse_headers(head: &[u8]) -> Headers {
    let text = String::from_utf8_lossy(head);
    let mut out: Vec<(String, String)> = vec![];
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r');
        if line.starts_with([' ', '\t']) {
            if let Some(last) = out.last_mut() {
                last.1.push(' ');
                last.1.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once(':')
            && !k.is_empty() && !k.contains(char::is_whitespace) {
                out.push((k.to_owned(), v.trim().to_owned()));
            }
    }
    Headers(out)
}

/// Parsed `Content-Type`: lowercase type/subtype and parameters (names lowercase, values unquoted).
fn parse_content_type(v: &str) -> (String, Vec<(String, String)>) {
    let mut it = split_params(v).into_iter();
    let ty = it.next().unwrap_or_default().trim().to_ascii_lowercase();
    let params = it
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            let v = v.trim();
            let v = if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') { v[1..v.len() - 1].replace("\\\"", "\"").replace("\\\\", "\\") } else { v.to_owned() };
            Some((k.trim().to_ascii_lowercase(), v))
        })
        .collect();
    (ty, params)
}

fn split_params(v: &str) -> Vec<String> {
    let mut out = vec![];
    let mut cur = String::new();
    let mut q = false;
    let mut esc = false;
    for c in v.chars() {
        if esc {
            cur.push(c);
            esc = false;
        } else if c == '\\' && q {
            cur.push(c);
            esc = true;
        } else if c == '"' {
            q = !q;
            cur.push(c);
        } else if c == ';' && !q {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

fn param<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
    params.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

/// Decodes quoted-printable to bytes (soft line breaks, `=XX`; invalid escapes kept literally).
pub fn decode_qp(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'=' {
            if s.get(i + 1) == Some(&b'\r') && s.get(i + 2) == Some(&b'\n') {
                i += 3;
                continue;
            }
            if s.get(i + 1) == Some(&b'\n') {
                i += 2;
                continue;
            }
            if let (Some(h), Some(l)) = (s.get(i + 1).and_then(|c| (*c as char).to_digit(16)), s.get(i + 2).and_then(|c| (*c as char).to_digit(16))) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(s[i]);
        i += 1;
    }
    out
}

fn decode_transfer(body: &[u8], cte: Option<&str>) -> Vec<u8> {
    match cte.map(|c| c.trim().to_ascii_lowercase()).as_deref() {
        Some("base64") => {
            let clean: Vec<u8> = body.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
            let eng = base64::engine::general_purpose::STANDARD;
            let eng_nopad = base64::engine::general_purpose::STANDARD_NO_PAD;
            eng.decode(&clean).or_else(|_| eng_nopad.decode(clean.iter().copied().filter(|b| *b != b'=').collect::<Vec<_>>())).unwrap_or_default()
        }
        Some("quoted-printable") => decode_qp(body),
        _ => body.to_vec(),
    }
}

const CP1252_HIGH: [char; 32] = ['\u{20AC}', '\u{81}', '\u{201A}', '\u{192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}', '\u{2C6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8D}', '\u{17D}', '\u{8F}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}', '\u{2DC}', '\u{2122}', '\u{161}', '\u{203A}', '\u{153}', '\u{9D}', '\u{17E}', '\u{178}'];

/// Bytes to text in the named charset: UTF-8, US-ASCII, ISO-8859-1 and Windows-1252 are handled, anything else is
/// read as UTF-8 with replacement characters.
pub fn decode_charset(bytes: &[u8], charset: Option<&str>) -> String {
    let cs = charset.map(|c| c.trim().trim_matches('"').to_ascii_lowercase()).unwrap_or_default();
    match cs.as_str() {
        "iso-8859-1" | "latin1" | "iso8859-1" => bytes.iter().map(|&b| b as char).collect(),
        "windows-1252" | "cp1252" | "iso-8859-15" => bytes.iter().map(|&b| if (0x80..0xa0).contains(&b) { CP1252_HIGH[(b - 0x80) as usize] } else { b as char }).collect(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Decodes RFC 2047 encoded words in a header value.
pub fn decode_header_text(v: &str) -> String {
    let mut out = String::new();
    let mut rest = v;
    let mut prev_encoded = false;
    while let Some(start) = rest.find("=?") {
        let (before, tail) = rest.split_at(start);
        let decoded = tail[2..].split_once('?').and_then(|(cs, t)| {
            let (enc, t) = t.split_once('?')?;
            let (data, after) = t.split_once("?=")?;
            let bytes = match enc.to_ascii_lowercase().as_str() {
                "b" => base64::engine::general_purpose::STANDARD.decode(data).ok()?,
                "q" => decode_qp(data.replace('_', " ").as_bytes()),
                _ => return None,
            };
            let cs = cs.split('*').next().unwrap_or(cs);
            Some((decode_charset(&bytes, Some(cs)), after))
        });
        match decoded {
            Some((text, after)) => {
                if !(prev_encoded && before.trim().is_empty()) {
                    out.push_str(before);
                }
                out.push_str(&text);
                rest = after;
                prev_encoded = true;
            }
            None => {
                out.push_str(before);
                out.push_str("=?");
                rest = &tail[2..];
                prev_encoded = false;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The address of a `From` header value.
pub fn address_of(v: &str) -> Option<String> {
    let a = match (v.rfind('<'), v.rfind('>')) {
        (Some(s), Some(e)) if s < e => &v[s + 1..e],
        _ => v,
    };
    let a = a.trim().trim_matches('"');
    (a.contains('@') && !a.contains(char::is_whitespace)).then(|| a.to_owned())
}

fn find_subslice(h: &[u8], n: &[u8], from: usize) -> Option<usize> {
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    (from..=h.len() - n.len()).find(|&i| &h[i..i + n.len()] == n)
}

fn split_multipart<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let delim = format!("--{boundary}");
    let d = delim.as_bytes();
    let mut parts = vec![];
    let mut pos = 0;
    let mut start: Option<usize> = None;
    while let Some(i) = find_subslice(body, d, pos) {
        let at_line_start = i == 0 || body[i - 1] == b'\n';
        if !at_line_start {
            pos = i + 1;
            continue;
        }
        if let Some(s) = start {
            // Strip the line break before the delimiter.
            let mut e = i;
            if e > s && body[e - 1] == b'\n' {
                e -= 1;
                if e > s && body[e - 1] == b'\r' {
                    e -= 1;
                }
            }
            parts.push(&body[s..e.max(s)]);
        }
        let after = i + d.len();
        if body.get(after..after + 2) == Some(b"--") {
            return parts;
        }
        // Skip to the end of the delimiter line.
        let eol = body[after..].iter().position(|&b| b == b'\n').map_or(body.len(), |p| after + p + 1);
        start = Some(eol);
        pos = eol;
        if parts.len() > MAX_PARTS {
            return parts;
        }
    }
    // Missing closing delimiter: the rest is the last part.
    if let Some(s) = start
        && s <= body.len() {
            parts.push(&body[s..]);
        }
    parts
}

fn is_calendar_name(n: &str) -> bool {
    let n = n.to_ascii_lowercase();
    n.ends_with(".ics") || n.ends_with(".vcs") || n.ends_with(".ical")
}

struct Walk {
    out: Extracted,
    parts_seen: usize,
}

fn walk(w: &mut Walk, raw: &[u8], depth: usize) {
    w.parts_seen += 1;
    if depth > MAX_DEPTH || w.parts_seen > MAX_PARTS {
        w.out.truncated = true;
        return;
    }
    let (head, body) = split_head_body(raw);
    let h = parse_headers(head);
    let (ty, params) = parse_content_type(h.get("content-type").unwrap_or("text/plain"));
    let disp = h.get("content-disposition").map(parse_content_type);
    let filename = disp.as_ref().and_then(|(_, p)| param(p, "filename").map(str::to_owned)).or_else(|| param(&params, "name").map(str::to_owned)).map(|f| decode_header_text(&f));
    if ty.starts_with("multipart/") {
        let Some(b) = param(&params, "boundary") else {
            w.out.truncated = true;
            return;
        };
        for p in split_multipart(body, b) {
            walk(w, p, depth + 1);
        }
        return;
    }
    if ty == "application/ms-tnef" || filename.as_deref().is_some_and(|f| f.eq_ignore_ascii_case("winmail.dat")) {
        w.out.tnef = true;
        return;
    }
    let calendar_type = ty == "text/calendar" || ty == "text/x-vcalendar" || ty == "application/ics";
    let calendar_file = filename.as_deref().is_some_and(is_calendar_name) && (ty == "application/octet-stream" || ty.starts_with("text/") || ty.starts_with("application/"));
    if !(calendar_type || calendar_file) {
        return;
    }
    let bytes = decode_transfer(body, h.get("content-transfer-encoding"));
    let text = decode_charset(&bytes, param(&params, "charset"));
    let attachment = disp.as_ref().is_some_and(|(d, _)| d == "attachment") || ty == "application/ics" || (calendar_file && !calendar_type);
    w.out.parts.push(CalendarPart { method: param(&params, "method").map(|m| m.trim().to_ascii_uppercase()), text, filename, attachment });
}

/// Finds the calendar parts of a message (`text/calendar`, `application/ics`, `.ics` attachments) at any depth.
/// Forwarded messages (`message/rfc822`) are not entered: a forwarded invitation is not an iTIP message to act on.
pub fn extract(raw: &[u8]) -> Result<Extracted> {
    if raw.len() > MAX_MESSAGE_BYTES {
        return Err(Error::parse("message too large"));
    }
    let (head, _) = split_head_body(raw);
    let h = parse_headers(head);
    let mut w = Walk { out: Extracted::default(), parts_seen: 0 };
    w.out.from = h.get("from").map(decode_header_text).and_then(|f| address_of(&f));
    w.out.subject = h.get("subject").map(decode_header_text);
    w.out.message_id = h.get("message-id").map(str::to_owned);
    walk(&mut w, raw, 0);
    Ok(w.out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ical::ExportOptions;
    use crate::itip;
    use chrono::TimeZone;
    use ex_pim::{Attendee, AttendeeKind, CalendarItem, Person, ResponseStatus};

    fn msg(subject: &str, location: &str) -> Message {
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
        let m = itip::prepare_new(
            CalendarItem {
                subject: subject.into(),
                location: location.into(),
                start: Some(Utc.with_ymd_and_hms(2026, 12, 7, 8, 0, 0).unwrap()),
                end: Some(Utc.with_ymd_and_hms(2026, 12, 7, 9, 0, 0).unwrap()),
                attendees: vec![Attendee { name: "Bob".into(), email: "bob@contoso.test".into(), kind: AttendeeKind::Required, response: ResponseStatus::Unknown }],
                ..Default::default()
            },
            Person { name: "Alice".into(), email: "alice@contoso.test".into() },
            now,
        );
        itip::request(&m, false, &ExportOptions::new(now)).unwrap()
    }

    fn opts() -> MimeOptions {
        MimeOptions::new(Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap())
    }

    #[test]
    fn a_given_text_body_gets_no_html_rendition() {
        // The meeting message keeps the body of the calendar item in its format.
        let mut o = opts();
        o.text = Some("agenda".into());
        let m = build(&msg("Planning", "Room 1"), &o).unwrap();
        assert!(m.contains("Content-Type: text/plain; charset=UTF-8"));
        assert!(!m.contains("text/html"));
        assert!(m.contains("\r\n\r\nagenda\r\n"));
        assert_eq!(extract(m.as_bytes()).unwrap().parts.len(), 1);
        o.html = Some("<b>agenda</b>".into());
        assert!(build(&msg("Planning", "Room 1"), &o).unwrap().contains("Content-Type: text/html; charset=UTF-8"));
    }

    #[test]
    fn built_message_has_the_expected_shape() {
        let m = build(&msg("Planning", "Room 1"), &opts()).unwrap();
        assert!(m.contains("From: <alice@contoso.test>\r\n"));
        assert!(m.contains("To: <bob@contoso.test>\r\n"));
        assert!(m.contains("Date: Tue, 01 Dec 2026 10:00:00 +0000\r\n"));
        assert!(m.contains("Content-Class: urn:content-classes:calendarmessage"));
        assert!(m.contains("multipart/alternative"));
        assert!(m.contains("Content-Type: text/plain; charset=UTF-8"));
        assert!(m.contains("Content-Type: text/html; charset=UTF-8"));
        assert!(m.contains("Content-Type: text/calendar; method=REQUEST; name=\"invite.ics\"; charset=UTF-8"));
        assert!(!m.contains("\n\n") && !m.replace("\r\n", "").contains('\r'), "CRLF only");
        let ex = extract(m.as_bytes()).unwrap();
        assert_eq!(ex.from.as_deref(), Some("alice@contoso.test"));
        assert_eq!(ex.subject.as_deref(), Some("Planning"));
        assert_eq!(ex.parts.len(), 1);
        assert_eq!(ex.parts[0].method.as_deref(), Some("REQUEST"));
        assert!(!ex.parts[0].attachment);
        let cals = ex.calendars();
        assert_eq!(cals.len(), 1);
        assert_eq!(cals[0].method, Some(Method::Request));
        assert_eq!(cals[0].events[0].summary.as_deref(), Some("Planning"));
    }

    #[test]
    fn non_ascii_and_injection() {
        let m = build(&msg("Besprechung über Käse \u{1F9C0}", "Büro 3"), &opts()).unwrap();
        assert!(m.contains("Subject: =?UTF-8?B?"));
        assert!(m.contains("quoted-printable"));
        let ex = extract(m.as_bytes()).unwrap();
        assert_eq!(ex.subject.as_deref(), Some("Besprechung über Käse \u{1F9C0}"));
        assert_eq!(ex.calendars()[0].events[0].summary.as_deref(), Some("Besprechung über Käse \u{1F9C0}"));
        // A subject with line breaks cannot add headers.
        let m = build(&msg("hi\r\nBcc: evil@evil.test", "x"), &opts()).unwrap();
        let head = m.split("\r\n\r\n").next().unwrap();
        assert!(!head.contains("\r\nBcc:"), "{head}");
        // Bad addresses are refused.
        let mut bad = msg("x", "y");
        bad.to = vec!["a@b.test>\r\nBcc: z@z.test".into()];
        assert!(build(&bad, &opts()).is_err());
        bad.to = vec![];
        assert!(build(&bad, &opts()).is_err());
    }

    #[test]
    fn attached_ics_is_processed_once() {
        let mut o = opts();
        o.attach_ics = true;
        let m = build(&msg("Planning", "Room 1"), &o).unwrap();
        assert!(m.contains("multipart/mixed"));
        let ex = extract(m.as_bytes()).unwrap();
        assert_eq!(ex.parts.len(), 2);
        assert!(ex.parts[1].attachment);
        assert_eq!(ex.calendars().len(), 1);
    }

    #[test]
    fn qp_round_trip() {
        let s = "Zeile mit Ümläut und = Zeichen \r\nund Leerzeichen am Ende \r\n".to_owned() + &"lang ".repeat(60) + "\r\nüber";
        let enc = encode_qp(&s);
        assert!(enc.split("\r\n").all(|l| l.len() <= 76), "{enc}");
        assert_eq!(String::from_utf8(decode_qp(enc.as_bytes())).unwrap(), s);
        assert_eq!(decode_qp(b"a=3Db=\r\nc =ZZ"), b"a=bc =ZZ");
    }

    #[test]
    fn foreign_shapes() {
        // Outlook-like: alternative with calendar part base64 encoded, Latin-1 header.
        let ics = "BEGIN:VCALENDAR\r\nMETHOD:CANCEL\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:u1\r\nDTSTAMP:20261201T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let b64 = base64_lines(ics.as_bytes());
        let raw = format!("From: =?iso-8859-1?Q?J=FCrgen_M=FCller?= <jm@example.test>\r\nSubject: =?utf-8?B?w5xiZXJzY2hyaWZ0?=\r\nContent-Type: multipart/mixed; boundary=\"outer\"\r\n\r\npreamble\r\n--outer\r\nContent-Type: multipart/alternative; boundary=inner\r\n\r\n--inner\r\nContent-Type: text/plain\r\n\r\nhello\r\n--inner\r\nContent-Type: text/calendar; method=CANCEL; charset=\"utf-8\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{b64}\r\n--inner--\r\n--outer\r\nContent-Type: application/octet-stream; name=\"winmail.dat\"\r\n\r\nxx\r\n--outer--\r\n");
        let ex = extract(raw.as_bytes()).unwrap();
        assert_eq!(ex.from.as_deref(), Some("jm@example.test"));
        assert_eq!(ex.subject.as_deref(), Some("Überschrift"));
        assert!(ex.tnef);
        assert_eq!(ex.parts.len(), 1);
        assert_eq!(ex.calendars()[0].method, Some(Method::Cancel));
        // Apple style: calendar as a named attachment with octet-stream, LF line ends, METHOD only in the header.
        let ics2 = "BEGIN:VCALENDAR\nVERSION:2.0\nBEGIN:VEVENT\nUID:u2\nDTSTAMP:20261201T100000Z\nDTSTART:20261224T100000Z\nEND:VEVENT\nEND:VCALENDAR\n";
        let raw = format!("Content-Type: multipart/mixed; boundary=b1\n\n--b1\nContent-Type: text/plain\n\nhi\n--b1\nContent-Type: application/octet-stream; name=\"meeting.ics\"\nContent-Disposition: attachment; filename=\"meeting.ics\"\n\n{ics2}\n--b1--\n");
        let ex = extract(raw.as_bytes()).unwrap();
        assert_eq!(ex.parts.len(), 1);
        assert!(ex.parts[0].attachment);
        assert_eq!(ex.calendars().len(), 1);
        // Content-type method fills a missing METHOD.
        let raw = format!("Content-Type: text/calendar; method=REPLY\n\n{ics2}");
        assert_eq!(extract(raw.as_bytes()).unwrap().calendars()[0].method, Some(Method::Reply));
        // Latin-1 / cp1252 body.
        let mut raw = b"Content-Type: text/calendar; charset=windows-1252\r\n\r\nBEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:u3\r\nSUMMARY:Caf".to_vec();
        raw.push(0xE9);
        raw.extend_from_slice(b" \x93x\x94\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
        let c = extract(&raw).unwrap().calendars();
        assert_eq!(c[0].events[0].summary.as_deref(), Some("Caf\u{e9} \u{201c}x\u{201d}"));
        // A forwarded message is not entered.
        let raw = format!("Content-Type: multipart/mixed; boundary=f\r\n\r\n--f\r\nContent-Type: message/rfc822\r\n\r\nContent-Type: text/calendar\r\n\r\n{ics2}\r\n--f--\r\n");
        assert!(extract(raw.as_bytes()).unwrap().parts.is_empty());
        // Plain mail.
        assert!(extract(b"Subject: x\r\n\r\njust text").unwrap().parts.is_empty());
    }

    #[test]
    fn hostile_messages_do_not_panic() {
        let nested: String = (0..200).map(|i| format!("Content-Type: multipart/mixed; boundary=b{i}\r\n\r\n--b{i}\r\n")).collect();
        let ex = extract(nested.as_bytes()).unwrap();
        assert!(ex.truncated);
        let many = format!("Content-Type: multipart/mixed; boundary=a\r\n\r\n{}", "--a\r\nContent-Type: text/calendar\r\n\r\nx\r\n".repeat(2000));
        let ex = extract(many.as_bytes()).unwrap();
        assert!(ex.parts.len() <= MAX_PARTS + 1);
        for s in ["", "\r\n\r\n", "Content-Type: multipart/mixed\r\n\r\nx", "Content-Type: multipart/mixed; boundary=\r\n\r\n--\r\n", "Content-Type: text/calendar\r\nContent-Transfer-Encoding: base64\r\n\r\n!!!!", "=?utf-8?B?"] {
            let _ = extract(s.as_bytes());
            let _ = decode_header_text(s);
        }
        assert!(extract(&vec![b'a'; MAX_MESSAGE_BYTES + 1]).is_err());
        // Truncated multipart (no closing delimiter) still yields the part.
        let raw = "Content-Type: multipart/alternative; boundary=z\r\n\r\n--z\r\nContent-Type: text/calendar; method=REQUEST\r\n\r\nBEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:t\r\nEND:VEVENT\r\n";
        assert_eq!(extract(raw.as_bytes()).unwrap().parts.len(), 1);
    }

    #[test]
    fn header_words() {
        assert_eq!(decode_header_text("=?UTF-8?Q?Caf=C3=A9_au_lait?="), "Café au lait");
        assert_eq!(decode_header_text("=?UTF-8?B?w6TDtg==?= =?UTF-8?B?w7w=?= plain"), "äöü plain");
        assert_eq!(address_of("\"Müller, J\" <jm@example.test>").as_deref(), Some("jm@example.test"));
        assert_eq!(address_of("jm@example.test").as_deref(), Some("jm@example.test"));
        assert_eq!(address_of("nobody"), None);
        assert!(encode_header_text(&"ä".repeat(100)).split("\r\n ").all(|w| w.len() <= 75));
    }
}
