//! The MIME an ActiveSync client gets for `BodyPreference` type 4.
//!
//! Exchange does not return the stored MIME stream: `BodyUtility.ConvertItemToMime` converts the *item* with
//! `ItemConversion.ConvertItemToMime` (`ItemToMimeConverter`). The converter writes the headers from item properties in
//! a fixed order, takes the display names of resolved participants from the directory, names the multipart boundaries
//! after the Message-ID, and writes the body from the item's text/HTML body: an HTML item becomes
//! `multipart/alternative` with the plain-text rendering first and the HTML second, a text item a single `text/plain`
//! part. Unlike the transport conversion (`ex_smtp::outbound`) the ActiveSync options keep pure-ASCII text as 7bit with
//! no `Content-Transfer-Encoding` header (the lab shows even a >998-character line that way) and base64 everything else.
//!
use crate::email::importance;
use base64::Engine;
use ex_store::{Flags, Item};
use mail_parser::{AddressList, Message};
use std::collections::HashMap;

/// Longest header line before the writer starts a continuation line (MimeStreamWriter folds at 76 columns).
const FOLD: usize = 76;

/// `MessageSentRepresentingFlags`; the header is written only when the enum is not `None`.
fn representing(item: &Item, msg: &Message<'_>, owner: Option<&str>) -> u8 {
    // MessageSentRepresentingTypeProperty: SendAs when the sender is not the item's creator, SendOnBehalfOf when
    // neither is the sent-representing participant. A stored draft keeps its creator; a delivered message's creator is
    // its sender. exmail has no creator entry id, so this is the draft case the lab records: a draft of the mailbox
    // owner whose From names someone else is sent as that person.
    let from = msg.from().and_then(|l| l.mailboxes().next()).and_then(|m| m.address());
    match (item.flags.contains(Flags::DRAFT), owner, from) {
        (true, Some(owner), Some(from)) if !from.eq_ignore_ascii_case(owner) => 1,
        _ => 0,
    }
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

fn is_atext(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-/=?^_`{|}~".contains(c)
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

/// The mailboxes of an address header: the directory's display name for an address of ours (Exchange resolves the
/// participant and takes `Participant.DisplayName`), else the name the header carried.
fn mailboxes(list: Option<AddressList<'_>>, names: &HashMap<String, String>) -> Vec<Mailbox> {
    let Some(list) = list else { return vec![] };
    list.mailboxes()
        .filter_map(|m| {
            let addr = m.address()?.trim().to_owned();
            if addr.is_empty() || !plain(&addr) {
                return None;
            }
            let name = names
                .get(&addr.to_ascii_lowercase())
                .cloned()
                .or_else(|| m.name().map(str::to_owned))
                .filter(|n| !n.trim().is_empty());
            Some((name, addr))
        })
        .collect()
}

fn header<'a>(msg: &'a Message<'_>, name: &str) -> Option<&'a str> {
    msg.headers().get(name).and_then(|h| h.value().as_text())
}

/// CRLF line endings (the converter writes the body's lines; the entity terminator is added by the writer).
fn crlf(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\r' => {
                out.push_str("\r\n");
                if it.peek() == Some(&'\n') {
                    it.next();
                }
            }
            '\n' => out.push_str("\r\n"),
            c => out.push(c),
        }
    }
    out
}

fn base64_wrapped(data: &[u8]) -> String {
    let enc = base64::engine::general_purpose::STANDARD.encode(data);
    let mut out = String::with_capacity(enc.len() + enc.len() / 76 * 2 + 2);
    for chunk in enc.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push_str("\r\n");
    }
    out
}

/// The RFC 2822 `Date` Exchange writes from `ItemSchema.SentTime`.
fn rfc2822(t: chrono::DateTime<chrono::Utc>) -> String {
    t.format("%a, %-d %b %Y %H:%M:%S +0000").to_string()
}

/// One entity of the converted message.
enum Entity {
    /// `text/plain` or `text/html`, the body of the item.
    Leaf { html: bool, body: String },
    /// The body of an HTML item: plain-text rendering then HTML.
    Alternative { text: String, html: String },
    Mixed(Vec<Entity>),
    Attachment { content_type: String, name: String, content_id: Option<String>, inline: bool, data: Vec<u8> },
}

fn boundary(index: usize, suffix: &str) -> String {
    format!("_{index:03}_{suffix}_")
}

fn write_leaf(out: &mut String, html: bool, body: &str, top: bool) {
    let d = crlf(body);
    // Text that is pure ASCII stays 7bit and the writer omits the CTE header; other text
    // takes the base64 encoder (utf-8). The declared charset follows the item's InternetCpid.
    let ascii = d.is_ascii() && !d.contains('\x1b');
    let charset = if ascii { "us-ascii" } else { "utf-8" };
    let ctype = if html { "text/html" } else { "text/plain" };
    out.push_str(&format!("Content-Type: {ctype}; charset=\"{charset}\"\r\n"));
    if !ascii {
        out.push_str("Content-Transfer-Encoding: base64\r\n");
    }
    if top {
        out.push_str("MIME-Version: 1.0\r\n");
    }
    out.push_str("\r\n");
    if ascii {
        out.push_str(&d);
        // The MIME writer terminates the part's last line; the item's body itself is not changed.
        if !d.ends_with("\r\n") {
            out.push_str("\r\n");
        }
    } else {
        out.push_str(&base64_wrapped(d.as_bytes()));
    }
}

fn write_attachment(out: &mut String, a: &Entity) {
    let Entity::Attachment { content_type, name, content_id, inline, data } = a else { return };
    out.push_str(&format!("Content-Type: {content_type}; name=\"{}\"\r\n", escape_param(name)));
    out.push_str("Content-Transfer-Encoding: base64\r\n");
    out.push_str(&format!(
        "Content-Disposition: {}; filename=\"{}\"\r\n",
        if *inline { "inline" } else { "attachment" },
        escape_param(name)
    ));
    if let Some(cid) = content_id {
        out.push_str(&format!("Content-ID: <{cid}>\r\n"));
    }
    out.push_str("\r\n");
    out.push_str(&base64_wrapped(data));
}

fn escape_param(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, '\r' | '\n')).collect::<String>().replace('\\', "\\\\").replace('"', "\\\"")
}

fn write_entity(out: &mut String, e: &Entity, suffix: &str, next: &mut usize, top: bool) {
    let index = *next;
    *next += 1;
    match e {
        Entity::Leaf { html, body } => write_leaf(out, *html, body, top),
        Entity::Attachment { .. } => write_attachment(out, e),
        Entity::Alternative { text, html } => {
            let b = boundary(index, suffix);
            out.push_str(&format!("Content-Type: multipart/alternative;\r\n\tboundary=\"{b}\"\r\n"));
            if top {
                out.push_str("MIME-Version: 1.0\r\n");
            }
            out.push_str("\r\n");
            for (child, body) in [(false, text), (true, html)] {
                out.push_str(&format!("--{b}\r\n"));
                write_leaf(out, child, body, false);
                out.push_str("\r\n");
            }
            out.push_str(&format!("--{b}--\r\n"));
        }
        Entity::Mixed(children) => {
            let b = boundary(index, suffix);
            out.push_str(&format!("Content-Type: multipart/mixed;\r\n\tboundary=\"{b}\"\r\n"));
            if top {
                out.push_str("MIME-Version: 1.0\r\n");
            }
            out.push_str("\r\n");
            for child in children {
                out.push_str(&format!("--{b}\r\n"));
                write_entity(out, child, suffix, next, false);
                out.push_str("\r\n");
            }
            out.push_str(&format!("--{b}--\r\n"));
        }
    }
}

/// (type, subtype, has a `method` parameter) of every part that would otherwise be an attachment; the iTIP calendar
/// part of a meeting message is converted into the message, not carried as an attachment.
fn part_kinds(msg: &Message<'_>) -> Vec<(String, String, bool)> {
    msg.attachments()
        .map(|p| {
            let ct = p.content_type();
            (
                ct.map(|c| c.ctype().to_ascii_lowercase()).unwrap_or_default(),
                ct.and_then(|c| c.subtype()).map(str::to_ascii_lowercase).unwrap_or_default(),
                ct.and_then(|c| c.attribute("method")).is_some(),
            )
        })
        .collect()
}

/// The converted MIME of `item` (protocol `BodyPreference` type 4).
pub fn render(item: &Item, msg: &Message<'_>, names: &HashMap<String, String>, owner: Option<&str>) -> Vec<u8> {
    let mut out = String::new();
    // One sender per item, as in `format_from`.
    out.push_str(&address_header("From", &mailboxes(msg.from(), names).into_iter().take(1).collect::<Vec<_>>()));
    out.push_str(&address_header("To", &mailboxes(msg.to(), names)));
    out.push_str(&address_header("Cc", &mailboxes(msg.cc(), names)));
    out.push_str(&if item.subject.is_empty() { "Subject:\r\n".to_owned() } else { text_header("Subject", &item.subject) });
    let topic = ex_store::conversation::topic(&item.subject);
    if !topic.is_empty() {
        out.push_str(&text_header("Thread-Topic", &topic));
    }
    let index = item.conv_index.clone().filter(|b| !b.is_empty()).unwrap_or_else(|| ex_store::conversation::new_index(item.received_at));
    out.push_str(&format!("Thread-Index: {}\r\n", base64::engine::general_purpose::STANDARD.encode(index)));
    match importance(msg) {
        2 => out.push_str("Importance: high\r\nX-Priority: 1\r\n"),
        0 => out.push_str("Importance: low\r\nX-Priority: 5\r\n"),
        _ => {}
    }
    if let Some(d) = header(msg, "Disposition-Notification-To") {
        let who = mailboxes(msg.from(), names);
        let list = if who.is_empty() { Vec::new() } else { who };
        if !d.trim().is_empty() && !list.is_empty() {
            out.push_str(&address_header("Disposition-Notification-To", &list));
        }
    }
    if header(msg, "Return-Receipt-To").is_some_and(|v| !v.trim().is_empty())
        && let Some((_, addr)) = mailboxes(msg.from(), names).first()
    {
        out.push_str(&format!("Return-Receipt-To: {addr}\r\n"));
    }
    let from = mailboxes(msg.from(), names);
    let sender = mailboxes(msg.sender(), names);
    if let Some((_, s)) = sender.first()
        && from.first().is_none_or(|(_, f)| f != s)
    {
        out.push_str(&address_header("Sender", &sender));
    }
    let rep = representing(item, msg, owner);
    if rep != 0 {
        out.push_str(&format!("X-MS-Exchange-MessageSentRepresentingType: {rep}\r\n"));
    }
    if let Some(s) = header(msg, "Sensitivity") {
        let s = s.trim().to_ascii_lowercase();
        if matches!(s.as_str(), "personal" | "private" | "company-confidential") {
            out.push_str(&format!("Sensitivity: {s}\r\n"));
        }
    }
    let date = item
        .sent_at
        .or_else(|| {
            header(msg, "Date").and_then(|v| chrono::DateTime::parse_from_rfc2822(v.trim()).ok()).map(|d| d.with_timezone(&chrono::Utc))
        })
        .unwrap_or(item.received_at);
    out.push_str(&format!("Date: {}\r\n", rfc2822(date)));
    let message_id = item
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
        .or_else(|| msg.message_id().map(str::to_owned))
        .map(|v| if v.starts_with('<') { v } else { format!("<{v}>") })
        .unwrap_or_else(|| format!("<{}@{}>", fallback_id(item), message_domain(msg)));
    out.push_str(&words("Message-ID", &message_id));
    if let Some(v) = header(msg, "References").filter(|v| !v.trim().is_empty()) {
        out.push_str(&words("References", v));
    }
    let cats: Vec<&str> = item.keywords.iter().map(String::as_str).filter(|k| !k.starts_with('$') && !k.starts_with('\\')).collect();
    if !cats.is_empty() {
        out.push_str(&words("Keywords", &cats.join(",")));
    }
    if let Some(v) = header(msg, "In-Reply-To").filter(|v| !v.trim().is_empty()) {
        out.push_str(&words("In-Reply-To", v));
    }
    out.push_str(&address_header("Reply-To", &mailboxes(msg.reply_to(), names)));
    out.push_str("Content-Language: en-US\r\n");
    let hidden = ex_assist::meeting::hidden_calendar_parts(&part_kinds(msg));
    let attachments: Vec<Entity> = msg
        .attachments()
        .enumerate()
        .filter(|(i, _)| !hidden[*i])
        .map(|(idx, p)| {
            let ct = p
                .content_type()
                .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")))
                .unwrap_or_else(|| "application/octet-stream".to_owned());
            Entity::Attachment {
                content_type: ct,
                name: p.attachment_name().map(str::to_owned).unwrap_or_else(|| format!("attachment{}", idx + 1)),
                content_id: p.content_id().map(|c| c.trim_matches(['<', '>']).to_owned()),
                inline: p.is_inline(),
                data: if p.is_message() { p.raw_body().to_vec() } else { p.decoded().into_owned() },
            }
        })
        .collect();
    out.push_str(&format!("X-MS-Has-Attach:{}\r\n", if attachments.is_empty() { "" } else { " yes" }));
    if item.flags.contains(Flags::FLAGGED) {
        out.push_str("X-Message-Flag: Flag for follow up\r\n");
    }
    out.push_str("X-MS-TNEF-Correlator:\r\n");
    out.push_str("X-MS-Exchange-Organization-RecordReviewCfmType: 0\r\n");

    // The item's body. An HTML body is multipart/alternative (text rendering, then HTML); a text body is a
    // single text/plain part. Attachments wrap the body in multipart/mixed.
    let has_html = crate::email::has_html_part(msg);
    let html = msg.body_html(0).map(|c| c.into_owned()).unwrap_or_default();
    let body = if has_html {
        let text = crate::htmlconv::html_to_text(&html);
        Entity::Alternative { text, html: item_html(&html) }
    } else {
        Entity::Leaf { html: false, body: msg.body_text(0).map(|c| c.into_owned()).unwrap_or_default() }
    };
    let root = if attachments.is_empty() {
        body
    } else {
        let mut children = vec![body];
        children.extend(attachments);
        Entity::Mixed(children)
    };
    let suffix: String = message_id.chars().filter(|c| c.is_alphanumeric()).take(55).collect();
    let suffix = if suffix.is_empty() { fallback_id(item) } else { suffix };
    let mut next = 0;
    write_entity(&mut out, &root, &suffix, &mut next, true);
    out.into_bytes()
}

/// The item's HTML body re-serialised by Exchange's HTML converter; the converter's meta names the charset the
/// converted MIME uses (us-ascii for an ASCII body).
fn item_html(html: &str) -> String {
    let out = crate::htmlconv::html_to_html(html);
    if out.is_ascii() { out.replacen("charset=utf-8", "charset=us-ascii", 1) } else { out }
}

/// A Message-ID local part when the item has none: a digest of the item's identity (Exchange uses a fresh GUID).
fn fallback_id(item: &Item) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(item.id.to_le_bytes());
    h.update(item.received_at.timestamp_nanos_opt().unwrap_or(0).to_le_bytes());
    h.update(item.subject.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The domain a Message-ID the client left out gets: the sender's primary address domain.
fn message_domain(msg: &Message<'_>) -> String {
    msg.from()
        .and_then(|l| l.mailboxes().next())
        .and_then(|m| m.address())
        .and_then(|a| a.rsplit_once('@').map(|(_, d)| d.to_owned()))
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "localhost".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mail_parser::MessageParser;

    const ID: &str = "<abc123def456@contoso.com>";

    fn item(raw: &[u8]) -> Item {
        let msg = MessageParser::new().parse(raw).unwrap();
        Item {
            id: 1,
            account_id: 1,
            folder_id: 1,
            uid: 1,
            item_class: "IPM.Note".into(),
            subject: msg.subject().unwrap_or_default().to_owned(),
            from_addr: msg.from().and_then(|l| l.mailboxes().next()).and_then(|m| m.address()).unwrap_or_default().to_owned(),
            to_addrs: String::new(),
            message_id: Some(ID.into()),
            sent_at: Some(chrono::DateTime::parse_from_rfc2822("Wed, 9 Dec 2026 01:01:10 +0000").unwrap().with_timezone(&chrono::Utc)),
            received_at: chrono::DateTime::parse_from_rfc2822("Wed, 9 Dec 2026 01:01:10 +0000").unwrap().with_timezone(&chrono::Utc),
            size: raw.len() as i64,
            flags: Flags::default(),
            keywords: vec![],
            blob: None,
            props: serde_json::Value::Null,
            modseq: 0,
            created_modseq: 0,
            conv_id: None,
            conv_index: Some(vec![
                1, 1, 221, 135, 120, 16, 98, 112, 207, 195, 239, 167, 192, 78, 129, 217, 103, 0, 254, 45, 227, 138,
            ]),
        }
    }

    fn names() -> HashMap<String, String> {
        HashMap::from([
            ("reatest1@contoso.com".to_owned(), "REA Test reatest1".to_owned()),
            ("reatest2@contoso.com".to_owned(), "REA Test reatest2".to_owned()),
        ])
    }

    const PLAIN: &[u8] = b"From: reatest2@contoso.com\r\nTo: reatest1@contoso.com\r\nSubject: body m1\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nplain body\r\n";
    const HTML: &[u8] = b"From: reatest2@contoso.com\r\nTo: reatest1@contoso.com\r\nSubject: body m3\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><body><p>hello <b>bold</b> world</p></body></html>\r\n";

    #[test]
    fn text_mime_matches_exchange() {
        let raw = PLAIN;
        let msg = MessageParser::new().parse(raw).unwrap();
        let mut it = item(raw);
        it.flags = Flags::default().with(Flags::DRAFT);
        // A draft the mailbox owner (reatest1) saves with someone else's From is sent as that person.
        let out = String::from_utf8(render(&it, &msg, &names(), Some("reatest1@contoso.com"))).unwrap();
        assert_eq!(
            out,
            "From: REA Test reatest2 <reatest2@contoso.com>\r\n\
             To: REA Test reatest1 <reatest1@contoso.com>\r\n\
             Subject: body m1\r\n\
             Thread-Topic: body m1\r\n\
             Thread-Index: AQHdh3gQYnDPw++nwE6B2WcA/i3jig==\r\n\
             X-MS-Exchange-MessageSentRepresentingType: 1\r\n\
             Date: Wed, 9 Dec 2026 01:01:10 +0000\r\n\
             Message-ID: <abc123def456@contoso.com>\r\n\
             Content-Language: en-US\r\n\
             X-MS-Has-Attach:\r\n\
             X-MS-TNEF-Correlator:\r\n\
             X-MS-Exchange-Organization-RecordReviewCfmType: 0\r\n\
             Content-Type: text/plain; charset=\"us-ascii\"\r\n\
             MIME-Version: 1.0\r\n\
             \r\n\
             plain body\r\n"
        );
    }

    #[test]
    fn html_mime_is_multipart_alternative_with_the_text_rendering_first() {
        let raw = HTML;
        let msg = MessageParser::new().parse(raw).unwrap();
        let out = String::from_utf8(render(&item(raw), &msg, &names(), None)).unwrap();
        // The text alternative is the HTML-to-text rendering; the HTML part is re-serialised with a us-ascii meta and
        // the boundary comes from the Message-ID.
        assert!(out.contains(
            "Content-Type: multipart/alternative;\r\n\tboundary=\"_000_abc123def456contosocom_\"\r\nMIME-Version: 1.0\r\n\r\n\
             --_000_abc123def456contosocom_\r\nContent-Type: text/plain; charset=\"us-ascii\"\r\n\r\nhello bold world\r\n\r\n\
             --_000_abc123def456contosocom_\r\nContent-Type: text/html; charset=\"us-ascii\"\r\n\r\n"
        ), "{out:?}");
        assert!(out.contains("<meta http-equiv=\"Content-Type\" content=\"text/html; charset=us-ascii\">"), "{out}");
        assert!(out.ends_with("</html>\r\n\r\n--_000_abc123def456contosocom_--\r\n"), "{out}");
    }

    #[test]
    fn non_ascii_text_is_base64_and_categories_and_flag_are_written() {
        let raw = "From: reatest2@contoso.com\r\nTo: reatest1@contoso.com\r\nSubject: body m2\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nGrüße\r\n".as_bytes();
        let msg = MessageParser::new().parse(raw).unwrap();
        let mut it = item(raw);
        it.keywords = vec!["Red category".into(), "Blue category".into(), "$system".into()];
        it.flags = Flags::default().with(Flags::FLAGGED);
        let out = String::from_utf8(render(&it, &msg, &names(), None)).unwrap();
        assert!(out.contains("Keywords: Red category,Blue category\r\n"), "{out}");
        assert!(out.contains("X-Message-Flag: Flag for follow up\r\n"), "{out}");
        assert!(out.contains("Content-Type: text/plain; charset=\"utf-8\"\r\nContent-Transfer-Encoding: base64\r\n"), "{out}");
        assert!(out.ends_with("\r\nR3LDvMOfZQ0K\r\n"), "{out}");
    }

    #[test]
    fn attachments_wrap_the_body_and_say_has_attach() {
        let raw = b"From: reatest2@contoso.com\r\nTo: reatest1@contoso.com\r\nSubject: a\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nbody\r\n--x\r\nContent-Type: application/pdf; name=\"a.pdf\"\r\nContent-Disposition: attachment; filename=\"a.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nSGVsbG8=\r\n--x--\r\n";
        let msg = MessageParser::new().parse(&raw[..]).unwrap();
        let out = String::from_utf8(render(&item(raw), &msg, &names(), None)).unwrap();
        assert!(out.contains("X-MS-Has-Attach: yes\r\n"), "{out}");
        assert!(out.contains("Content-Type: multipart/mixed;\r\n\tboundary=\"_000_abc123def456contosocom_\"\r\n"), "{out}");
        assert!(out.contains("Content-Type: application/pdf; name=\"a.pdf\"\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=\"a.pdf\"\r\n\r\nSGVsbG8=\r\n"), "{out}");
    }
}
