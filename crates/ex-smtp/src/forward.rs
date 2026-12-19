//! The content of a reply or a forward: the original's body in the format it came in below the new text, its inline
//! pictures and, for a forward, its attachments ([`entity`]). Inbox rules, ActiveSync and EWS / OWA compose with it.
//! [`forward`] is the whole message an inbox rule sends.
//!
//! Lab: tests/live/rule_forward_probe.py, tests/live/reply_forward_probe.py (2026-12-16).
//!
//! Differences that remain: the text goes out as UTF-8 (Exchange's charset detector picks the smallest charset that
//! fits); the labels and the date are en-US whatever the mailbox's culture; the plain copy next to an HTML body is the
//! original's own when it has one (Exchange makes one from the HTML) and a generated one does not show link targets.
//! A forwarded meeting message keeps its calendar part as it came and is from the mailbox owner (from the
//! organizer, the forwardees as attendees, `When:` / `Where:` instead of `To:` / `Cc:`). Encrypted mail is carried as
//! its `smime.p7m` attachment (Exchange cannot open it either).

pub use crate::autoreply::thread_headers;
use crate::{mime, rule_message};
use base64::Engine;
use chrono::{DateTime, Utc};
use ex_cal::Zone;
use mail_parser::{Message, MessagePart, PartKind};

/// Who forwards, to whom, and how names and times are shown.
pub struct Options<'a> {
    pub from_name: &'a str,
    pub from_address: &'a str,
    pub to: &'a [String],
    /// `ReplyForwardConfiguration.TimeZone`: the zone of the `Sent:` line.
    pub zone: &'a Zone,
    /// The directory's display name of an address.
    // The participants of a delivered message are resolved against the directory.
    pub display_name: &'a (dyn Fn(&str) -> Option<String> + Sync),
    pub now: DateTime<Utc>,
}

/// `SubjectProperty.ComputeSubjectPrefix`: up to three letters, a colon and a space are the prefix; the rest is the
/// normalized subject. Only one prefix is taken off (`Re: RE: x` is forwarded as `FW: RE: x`).
pub fn normalized_subject(subject: &str) -> &str {
    let mut chars = subject.char_indices();
    for _ in 0..4 {
        match chars.next() {
            Some((i, ':')) => return subject[i + 1..].strip_prefix(' ').unwrap_or(subject),
            Some((_, c)) if c.is_alphabetic() => {}
            _ => break,
        }
    }
    subject
}

fn one_line(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// RFC 2047 encoded words when the text is not ASCII, each within the 75 characters a word may have.
fn encoded(s: &str) -> String {
    let s = one_line(s);
    if s.is_ascii() {
        return s;
    }
    let mut words: Vec<String> = vec![String::new()];
    for c in s.chars() {
        if words.last().is_some_and(|w| w.len() + c.len_utf8() > 45) {
            words.push(String::new());
        }
        if let Some(w) = words.last_mut() {
            w.push(c);
        }
    }
    words.iter().map(|w| format!("=?utf-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(w))).collect::<Vec<_>>().join("\r\n ")
}

fn base64_lines(data: &[u8]) -> String {
    let enc = base64::engine::general_purpose::STANDARD.encode(data);
    enc.as_bytes().chunks(76).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect::<Vec<_>>().join("\r\n")
}

fn crlf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n")
}

pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// The `Thread-Topic` of a message with this subject; nothing for an empty one.
pub fn thread_topic(subject: &str) -> String {
    let topic = normalized_subject(subject);
    if topic.trim().is_empty() { String::new() } else { format!("Thread-Topic: {}\r\n", encoded(topic)) }
}

/// The header of the new message up to its `MIME-Version`.
fn header(original: &[u8], subject: &str, o: &Options) -> String {
    let name = o.from_name.replace(['"', '\\'], "");
    let name = if name.is_ascii() { format!("\"{}\"", one_line(&name)) } else { encoded(&name) };
    let topic = normalized_subject(subject);
    let mut out = format!("From: {name} <{}>\r\nTo: {}\r\nSubject: {}\r\n", o.from_address, o.to.join(",\r\n "), encoded(&format!("FW: {topic}")));
    out.push_str(&thread_topic(subject));
    out.push_str(&crate::autoreply::thread_headers(original, o.now));
    match rule_message::importance(original) {
        2 => out.push_str("Importance: high\r\n"),
        0 => out.push_str("Importance: low\r\n"),
        _ => {}
    }
    match rule_message::sensitivity(original) {
        1 => out.push_str("Sensitivity: personal\r\n"),
        2 => out.push_str("Sensitivity: private\r\n"),
        3 => out.push_str("Sensitivity: company-confidential\r\n"),
        _ => {}
    }
    for v in mime::header_values(original, crate::autoreply::LOOP_HEADER).iter().map(String::as_str).chain([o.from_address]) {
        out.push_str(&format!("{}: {}\r\n", crate::autoreply::LOOP_HEADER, one_line(v)));
    }
    out.push_str("MIME-Version: 1.0\r\n");
    out
}

/// The label and value pairs of the block above the original.
fn header_fields(m: &mail_parser::Message<'_>, o: &Options) -> Vec<(&'static str, String)> {
    let show = |b: mail_parser::Mailbox<'_>| {
        let address = b.address().unwrap_or_default();
        (o.display_name)(address).or_else(|| b.name().map(str::to_owned).filter(|n| !n.trim().is_empty())).unwrap_or_else(|| address.to_owned())
    };
    let list = |l: Option<mail_parser::AddressList<'_>>| l.into_iter().flat_map(|l| l.mailboxes().collect::<Vec<_>>()).map(show).filter(|s| !s.is_empty()).collect::<Vec<_>>();
    let from = list(m.from()).into_iter().next().unwrap_or_default();
    let sender = list(m.sender()).into_iter().next().unwrap_or_default();
    let mut out = Vec::new();
    // `LocalizedString.Format` of `ClientStrings.OnBehalfOf`, with the blanks the sentence needs.
    let shown = match (sender.is_empty() || sender.eq_ignore_ascii_case(&from), from.is_empty()) {
        (true, _) => from,
        (false, true) => sender,
        (false, false) => format!("{sender} On Behalf Of {from}"),
    };
    if !shown.is_empty() {
        out.push(("From:", shown));
    }
    if let Some(t) = m.date().filter(mail_parser::DateTime::is_valid).and_then(|d| DateTime::from_timestamp(d.to_timestamp(), 0)) {
        out.push(("Sent:", sent_time(t, o.zone)));
    }
    for (label, names) in [("To:", list(m.to())), ("Cc:", list(m.cc()))] {
        if !names.is_empty() {
            out.push((label, names.join("; ")));
        }
    }
    out.push(("Subject:", m.subject().unwrap_or_default().to_owned()));
    out.into_iter().map(|(k, v)| (k, one_line(&v))).collect()
}

/// `ClientStrings.SentTime` ("{0} {1} {2}"): the long date, the long time and the display name of the zone.
fn sent_time(t: DateTime<Utc>, zone: &Zone) -> String {
    let name = if zone.is_utc() { "UTC".to_owned() } else { zone.windows_name().unwrap_or_else(|| zone.name()) };
    let shown = ex_cal::mapi_recur::zone_display_name(&name).map_or(name.clone(), str::to_owned);
    format!("{} {shown}", zone.to_local(t).format("%A, %B %-d, %Y %-I:%M:%S %p"))
}

/// An HTML document taken apart: what its `<html>` and `<body>` tags say, its head and its body.
#[derive(Default)]
struct Html {
    html_attributes: String,
    body_attributes: String,
    head: String,
    body: String,
}

/// The end of the tag that starts at `at` (after its `>`); a `>` inside a quoted attribute value does not end it.
fn tag_end(s: &str, at: usize) -> usize {
    let mut quote = None;
    let mut after_equals = false;
    for (i, b) in s.bytes().enumerate().skip(at + 1) {
        match (quote, b) {
            (Some(q), b) if b == q => quote = None,
            (Some(_), _) => {}
            (None, b'>') => return i + 1,
            (None, b'"' | b'\'') if after_equals => quote = Some(b),
            _ => {}
        }
        if !b.is_ascii_whitespace() {
            after_equals = b == b'=';
        }
    }
    s.len()
}

/// The attributes of a tag without event handlers and script links.
fn safe_attributes(attributes: &str) -> String {
    let lower = attributes.to_ascii_lowercase();
    if !lower.contains("on") && !lower.contains("script") && !lower.contains('&') {
        return attributes.to_owned();
    }
    let b = attributes.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let name_at = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' {
            i += 1;
        }
        let name = lower[name_at..i].to_owned();
        let mut j = i;
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        let mut value = String::new();
        if b.get(j) == Some(&b'=') {
            j += 1;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            let from = j;
            match b.get(j).copied() {
                Some(q @ (b'"' | b'\'')) => {
                    j += 1;
                    while j < b.len() && b[j] != q {
                        j += 1;
                    }
                    j = (j + 1).min(b.len());
                }
                _ => {
                    while j < b.len() && !b[j].is_ascii_whitespace() {
                        j += 1;
                    }
                }
            }
            value = lower[from..j].chars().filter(|c| !c.is_whitespace() && !c.is_control() && !matches!(c, '"' | '\'')).collect();
            i = j;
        }
        // A character reference can spell the scheme of a link; a link that starts with one is not kept.
        let link = matches!(name.as_str(), "href" | "src" | "action" | "background" | "formaction" | "xlink:href");
        let script = link && (value.starts_with("javascript:") || value.starts_with("vbscript:") || value.starts_with('&') || (value.contains("&#") && value.split("&#").next().is_some_and(|p| "javascript:".starts_with(p) || "vbscript:".starts_with(p))));
        if !(name.len() > 2 && name.starts_with("on")) && !script {
            out.push_str(&attributes[start..i]);
        }
        if i == start {
            break;
        }
    }
    out
}

/// Splits a document and drops what may run; everything else stays as it was written.
fn take_apart(html: &str) -> Html {
    let mut d = Html::default();
    let lower = html.to_ascii_lowercase();
    let mut in_head = false;
    let mut i = 0;
    while i < html.len() {
        let out = if in_head { &mut d.head } else { &mut d.body };
        let Some(lt) = lower[i..].find('<').map(|p| i + p) else {
            out.push_str(&html[i..]);
            break;
        };
        out.push_str(&html[i..lt]);
        if lower[lt..].starts_with("<!--") {
            let end = lower[lt..].find("-->").map_or(html.len(), |p| lt + p + 3);
            out.push_str(&html[lt..end]);
            i = end;
            continue;
        }
        let closing = lower[lt + 1..].starts_with('/');
        let name_at = lt + 1 + usize::from(closing);
        let name_end = lower[name_at..].find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '!' | '?'))).map_or(html.len(), |p| name_at + p);
        let name = &lower[name_at..name_end];
        if !name.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '!' | '?')) {
            // Not a tag ("a < b").
            out.push('<');
            i = lt + 1;
            continue;
        }
        let end = tag_end(html, lt);
        let attributes = html[name_end..end].strip_suffix('>').unwrap_or(&html[name_end..end]);
        i = end;
        match name {
            "html" if !closing => d.html_attributes = safe_attributes(attributes),
            "body" => {
                in_head = false;
                if !closing && d.body_attributes.is_empty() {
                    d.body_attributes = safe_attributes(attributes);
                }
            }
            "head" => in_head = !closing,
            "html" | "!doctype" | "?xml" => {}
            "script" => {
                if !closing {
                    i = lower[end..].find("</script").map_or(html.len(), |p| end + p);
                }
            }
            "style" | "title" if !closing => {
                // Raw text up to the end tag.
                let to = lower[end..].find(&format!("</{name}")).map_or(html.len(), |p| end + p);
                out.push_str(&html[lt..to]);
                i = to;
            }
            "applet" | "object" | "embed" | "iframe" | "frame" | "frameset" | "base" => {}
            // The charset is that of the new message; a refresh would leave it.
            "meta" if lower[lt..end].contains("charset") || lower[lt..end].contains("refresh") => {}
            _ => {
                out.push_str(&html[lt..name_end]);
                out.push_str(&safe_attributes(attributes));
                if html[lt..end].ends_with('>') {
                    out.push('>');
                }
            }
        }
    }
    d
}

/// Whether the HTML shows the part (`cid:` of its Content-ID, or its Content-Location).
fn shown_by(part: &MessagePart<'_>, html: &str) -> bool {
    let id = part.content_id().map(|c| c.trim_matches(['<', '>']).to_ascii_lowercase()).filter(|c| !c.is_empty());
    let location = part.content_location().map(str::to_ascii_lowercase).filter(|l| !l.is_empty());
    id.is_some_and(|id| html.contains(&format!("cid:{id}")) || html.contains(&format!("cid:{}", id.replace('@', "%40")))) || location.is_some_and(|l| html.contains(&l))
}

/// The text of a body part; one that names no charset and is not UTF-8 is read as Windows-1252.
fn part_text(p: &MessagePart<'_>) -> String {
    let declared = p.content_type().is_some_and(|c| c.has_attribute("charset"));
    if declared { p.text().unwrap_or_default().into_owned() } else { crate::template_body::html_text(&p.decoded()) }
}

/// The entity of `parts` in a multipart, or the one part itself.
fn multipart(subtype: &str, parts: Vec<Vec<u8>>) -> Vec<u8> {
    if parts.len() == 1 {
        return parts.into_iter().next().unwrap_or_default();
    }
    let b = format!("=_fwd_{}", uuid::Uuid::new_v4().simple());
    let mut out = format!("Content-Type: multipart/{subtype}; boundary=\"{b}\"\r\n\r\n").into_bytes();
    for p in parts {
        out.extend_from_slice(format!("--{b}\r\n").as_bytes());
        out.extend_from_slice(&p);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{b}--\r\n").as_bytes());
    out
}

fn text_entity(subtype: &str, text: &str) -> Vec<u8> {
    format!("Content-Type: text/{subtype}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}", base64_lines(crlf(text).as_bytes())).into_bytes()
}

/// A part as the original has it, header included; `disposition` is what it is in the new message.
fn raw_entity(p: &MessagePart<'_>, disposition: Option<&str>) -> Vec<u8> {
    let mut out = String::new();
    let mut disposed = false;
    // The header of the only part of a message is among those of the message.
    for (n, v) in mime::headers(p.raw_headers()).iter().filter(|(n, _)| p.parent().is_some() || n.to_ascii_lowercase().starts_with("content-")) {
        match disposition {
            Some(d) if n.eq_ignore_ascii_case("content-disposition") => {
                disposed = true;
                out.push_str(&format!("{n}: {d}{}\r\n", v.find(';').map_or("", |i| &v[i..])));
            }
            _ => out.push_str(&format!("{n}: {v}\r\n")),
        }
    }
    if let Some(d) = disposition.filter(|_| !disposed) {
        out.push_str(&format!("Content-Disposition: {d}\r\n"));
    }
    out.push_str("\r\n");
    let mut out = out.into_bytes();
    out.extend_from_slice(p.raw_body());
    out
}

fn is_text(p: &MessagePart<'_>) -> bool {
    matches!(p.kind(), PartKind::Text | PartKind::Html)
}

/// The body of a message: its HTML taken apart, when it has any, and its text.
pub struct Body {
    html: Option<Html>,
    text: String,
}

impl Body {
    pub fn of(m: &Message<'_>) -> Self {
        let parts: Vec<MessagePart<'_>> = m.html_body().filter(is_text).collect();
        let text = m.text_body().zip(m.text_bodies()).filter(|(p, _)| is_text(p)).map(|(p, t)| if matches!(p.kind(), PartKind::Text) { part_text(&p) } else { t.into_owned() }).collect::<Vec<_>>().join("\r\n");
        if !parts.iter().any(|p| matches!(p.kind(), PartKind::Html)) {
            return Self { html: None, text };
        }
        let mut html = Html::default();
        for p in &parts {
            let content = part_text(p);
            if matches!(p.kind(), PartKind::Html) {
                let d = take_apart(&content);
                html.head.push_str(&d.head);
                if html.html_attributes.is_empty() {
                    html.html_attributes = d.html_attributes;
                }
                if html.body_attributes.is_empty() {
                    html.body_attributes = d.body_attributes;
                }
                html.body.push_str(&format!("{}\r\n", d.body));
            } else {
                html.body.push_str(&format!("<div>{}</div>\r\n", lines_to_html(&content)));
            }
        }
        Self { html: Some(html), text }
    }

    /// A body that is not in a message: an HTML document (`text` is its text), or only `text`.
    pub fn new(html: Option<&str>, text: String) -> Self {
        Self { html: html.map(take_apart), text }
    }

    pub fn is_html(&self) -> bool {
        self.html.is_some()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The HTML as a fragment that can stand in the body of another document: its style sheets and what its body holds.
    // The injected prefix is converted into the body of the target (lab: the style sheet stands before the text).
    pub fn fragment(&self) -> Option<String> {
        let html = self.html.as_ref()?;
        let lower = html.head.to_ascii_lowercase();
        let mut out = String::new();
        let mut at = 0;
        while let Some(from) = lower[at..].find("<style").map(|p| at + p) {
            let to = lower[from..].find("</style>").map_or(html.head.len(), |p| from + p + "</style>".len());
            out.push_str(&html.head[from..to]);
            if !lower[from..to].ends_with("</style>") {
                out.push_str("</style>");
            }
            out.push_str("\r\n");
            at = to;
        }
        out.push_str(html.body.trim());
        out.push_str("\r\n");
        Some(out)
    }
}

fn lines_to_html(text: &str) -> String {
    escape(text).replace("\r\n", "\n").replace('\n', "<br>\r\n").replace("  ", "&nbsp; ")
}

/// What stands above the original. With `html` the new message has an HTML body, without it is plain text.
pub struct Above {
    /// A fragment (see [`Body::fragment`]).
    pub html: Option<String>,
    pub text: String,
}

/// A message whose attachments the new one takes.
pub struct Source<'a> {
    pub message: &'a Message<'a>,
    /// Only the pictures its HTML shows (a reply).
    pub inline_only: bool,
    /// Its calendar part too (a forwarded meeting message).
    pub calendar: bool,
}

/// The body and the attachments of the new message as a MIME entity, its `Content-` header included.
pub fn entity(above: &Above, original: &Body, sources: &[Source<'_>]) -> Vec<u8> {
    let mut alternatives = vec![text_entity("plain", &format!("{}{}\r\n", above.text, original.text))];
    let mut shown = None;
    if let Some(new) = &above.html {
        let html = match &original.html {
            Some(o) => {
                let head = if o.head.trim().is_empty() { String::new() } else { format!("{}\r\n", o.head.trim()) };
                format!(
                    "<html{}>\r\n<head>\r\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\r\n{head}</head>\r\n<body{}>\r\n{new}<div>\r\n{}\r\n</div>\r\n</body>\r\n</html>\r\n",
                    o.html_attributes, o.body_attributes, o.body.trim_end()
                )
            }
            None => format!(
                "<html>\r\n<head>\r\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\r\n<meta name=\"Generator\" content=\"Microsoft Exchange Server\">\r\n\
                 <!-- converted from text --><style><!-- .EmailQuote {{ margin-left: 1pt; padding-left: 4pt; border-left: #800000 2px solid; }} --></style>\r\n</head>\r\n<body>\r\n\
                 <div>\r\n{new}</div>\r\n<font size=\"2\"><span style=\"font-size:10pt;\">\r\n<div class=\"PlainText\">{}</div>\r\n</span></font>\r\n</body>\r\n</html>\r\n",
                lines_to_html(&original.text)
            ),
        };
        alternatives.push(text_entity("html", &html));
        shown = Some(html.to_ascii_lowercase());
    }

    let (mut related, mut attached) = (Vec::new(), Vec::new());
    for s in sources {
        let parts = || s.message.root().parts().filter(|p| !p.is_multipart() && !(is_text(p) && (p.in_text_body() || p.in_html_body())));
        let is = |p: &MessagePart<'_>, t: &str, s: &str| p.content_type().is_some_and(|c| c.ctype().eq_ignore_ascii_case(t) && c.subtype().is_some_and(|x| x.eq_ignore_ascii_case(s)));
        let itip = |p: &MessagePart<'_>| is(p, "text", "calendar") && p.content_type().is_some_and(|c| c.has_attribute("method"));
        let meeting = parts().any(|p| itip(&p));
        // A plain answer to an HTML message has the pictures of that HTML as attachments.
        let own: String = if s.inline_only && shown.is_none() { s.message.html_body().filter(is_text).map(|p| part_text(&p).to_ascii_lowercase()).collect() } else { String::new() };
        for p in parts() {
            // Exchange answers and forwards what a signed message says (`FetchSmimeContent`); the signature would not fit.
            if is(&p, "application", "pkcs7-signature") || is(&p, "application", "x-pkcs7-signature") {
                continue;
            }
            if meeting && (itip(&p) || (!s.calendar && (is(&p, "text", "calendar") || is(&p, "application", "ics")))) {
                if s.calendar {
                    alternatives.push(raw_entity(&p, None));
                }
            } else if shown.as_deref().is_some_and(|h| shown_by(&p, h)) {
                related.push(raw_entity(&p, Some("inline")));
            } else if !s.inline_only || shown_by(&p, &own) {
                attached.push(raw_entity(&p, Some("attachment")));
            }
        }
    }
    related.insert(0, multipart("alternative", alternatives));
    attached.insert(0, multipart("related", related));
    multipart("mixed", attached)
}

/// The forward of `original`: `None` when it cannot be parsed.
pub fn forward(original: &[u8], o: &Options) -> Option<Vec<u8>> {
    let m = mail_parser::MessageParser::default().parse(original)?;
    let fields = header_fields(&m, o);
    let body = Body::of(&m);
    let text: String = fields.iter().map(|(k, v)| format!("{k} {v}\r\n")).collect();
    let above = if body.is_html() {
        let lines: String = fields.iter().map(|(k, v)| format!("<b>{k}</b> {}<br>\r\n", escape(v))).collect();
        Above {
            html: Some(format!(
                "<strong>\r\n<div><font face=\"Tahoma\" color=\"#000000\" size=\"2\">&nbsp;</font></div>\r\n</strong>\r\n\
                 <hr tabindex=\"-1\" style=\"display:inline-block; width:98%\">\r\n<font face=\"Tahoma\" size=\"2\">{lines}</font><br>\r\n<div></div>\r\n"
            )),
            text: format!("\r\n{}\r\n{text}\r\n", "_".repeat(32)),
        }
    } else {
        Above { html: None, text: format!("\r\n\r\n\r\n{}\r\n{text}\r\n", "_".repeat(40)) }
    };
    let mut out = header(original, m.subject().unwrap_or_default(), o).into_bytes();
    out.extend_from_slice(&entity(&above, &body, &[Source { message: &m, inline_only: false, calendar: true }]));
    Some(out)
}

/// The forward of `original` as an attachment: an empty text and the message itself.
pub fn forward_as_attachment(original: &[u8], o: &Options) -> Vec<u8> {
    let subject = mail_parser::MessageParser::new().parse_headers(original).and_then(|m| m.subject().map(str::to_owned)).unwrap_or_default();
    let mut message = b"Content-Type: message/rfc822\r\nContent-Disposition: attachment\r\n\r\n".to_vec();
    message.extend_from_slice(original);
    let mut out = header(original, &subject, o).into_bytes();
    out.extend_from_slice(&multipart("mixed", vec![b"Content-Type: text/plain; charset=us-ascii\r\n\r\n".to_vec(), message]));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_prefix_of_up_to_three_letters_is_taken_off() {
        for (s, n) in [("RE: x", "x"), ("Re: RE: x", "RE: x"), ("Fwd: x", "x"), ("Note: x", "Note: x"), ("RE:x", "RE:x"), ("é: x", "x"), ("x", "x"), ("", ""), (": x", "x"), ("R1: x", "R1: x")] {
            assert_eq!(normalized_subject(s), n, "{s}");
        }
    }

    #[test]
    fn html_keeps_its_layout_and_loses_its_scripts() {
        let d = take_apart(
            "<!DOCTYPE html><html xmlns:v=\"urn:v\"><head><meta charset=koi8-r><style>p>a{color:red}</style><script>if (a<b) x()</script></head>\
             <BODY bgcolor=\"#fff\" onload=\"x()\"><p title=\"a>b\">1 < 2</p><!--[if mso]><v:x/><![endif]--><a href=\"https://e.test/?a=1&amp;b=2\" onclick='y()'>l</a>\
             <a href=\" java\nscript:z()\">m</a><iframe src=x></iframe><img src=\"cid:a\"></body></html>",
        );
        assert_eq!(d.html_attributes, " xmlns:v=\"urn:v\"");
        assert_eq!(d.body_attributes, " bgcolor=\"#fff\"");
        assert_eq!(d.head, "<style>p>a{color:red}</style>");
        assert!(d.body.starts_with("<p title=\"a>b\">1 < 2</p><!--[if mso]><v:x/><![endif]--><a href=\"https://e.test/?a=1&amp;b=2\">l</a>"), "{}", d.body);
        assert!(d.body.ends_with("<a>m</a><img src=\"cid:a\">"), "{}", d.body);
    }

    #[test]
    fn broken_html_does_not_panic() {
        for s in ["<", "</", "<a href=\"", "<a href", "<body", "<script", "<style>x", "<!--", "é<é é=é>é", "<a =x>", "<a onx=\u{e9}\"", "<p / / on", "İ<b onclick=İ>İ</b>"] {
            take_apart(s);
        }
    }
}
