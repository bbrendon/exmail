//! MIME helpers: parse a stored message into an editable [`MimeDoc`], rebuild MIME from it (EWS `CreateItem`,
//! `UpdateItem`, attachments), and small header utilities.

use std::collections::HashMap;
use mail_builder::{MessageBuilder, headers::address::Address};
use mail_parser::MessageParser;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Person {
    pub name: String,
    pub email: String,
}

#[derive(Debug, Clone, Default)]
pub struct Att {
    pub name: String,
    pub content_type: String,
    pub content_id: Option<String>,
    pub content_location: Option<String>,
    pub inline: bool,
    pub size: usize,
    pub data: Vec<u8>,
    /// Persistent id of a calendar/contact/task attachment (`PimAttachment::id`); empty for MIME attachments.
    pub pim_id: String,
}

#[derive(Debug, Clone, Default)]
pub struct MimeDoc {
    pub from: Option<Person>,
    pub sender: Option<Person>,
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    pub bcc: Vec<Person>,
    pub reply_to: Vec<Person>,
    pub subject: String,
    pub text: Option<String>,
    /// `text` is the parser's rendering of an HTML-only message, not a text part of the message.
    pub text_converted: bool,
    pub html: Option<String>,
    pub attachments: Vec<Att>,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    /// "Low" | "Normal" | "High"
    pub importance: Option<String>,
    pub sensitivity: Option<String>,
    pub read_receipt_to: Option<String>,
    /// `Return-Receipt-To`: `PidTagOriginatorDeliveryReportRequested` (`IsDeliveryReceiptRequested`).
    pub delivery_receipt_to: Option<String>,
    pub date: Option<i64>,
    /// Further `Name: value` headers to keep (EWS `InternetMessageHeaders`).
    pub extra_headers: Vec<(String, String)>,
    /// The bytes of the header block, without the empty line that ends it: the value of
    /// `PidTagTransportMessageHeaders`, which the store keeps next to the MIME content.
    pub header_bytes: usize,
    /// The message carries an iTIP calendar part (`text/calendar` with a `method`): a meeting request/response/
    /// cancellation, whose stored message has the calendar properties (`PidTagStartDate`, ...).
    pub has_calendar: bool,
    /// The message has an S/MIME class: `attachments` holds `smime.p7m`, which [`build`] writes back as the content. The
    /// value is the `Content-Type` an encrypted or opaque-signed message declares.
    pub smime: Option<String>,
    /// This is the opened content of a signed message ([`parse_opened`]), which is only read; the message as stored.
    pub outer: Option<Box<MimeDoc>>,
}

impl MimeDoc {
    /// `HasAttachmentProperty` (XSO `ItemSchema.HasAttachment`): PidTagHasAttachments and not `AllAttachmentsHidden`;
    /// `ItemSchema.IsAttachmentHidden` is `IAttachmentHandle.IsInline`, so a message whose attachments are all inline
    /// (images of the HTML body) has none. The attachment list of the item still shows them (`IsInline`).
    pub fn has_visible_attachments(&self) -> bool {
        self.attachments.iter().any(|a| !a.inline)
    }
}

fn people(list: Option<mail_parser::AddressList<'_>>) -> Vec<Person> {
    list.map(|l| {
        l.mailboxes()
            .filter_map(|m| {
                m.address().map(|a| Person { name: m.name().unwrap_or_default().to_owned(), email: a.to_owned() })
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Parses raw RFC 5322 into an editable document (bodies decoded to UTF-8, attachments decoded).
pub fn parse_doc(raw: &[u8], with_data: bool) -> MimeDoc {
    let Some(msg) = MessageParser::default().parse(raw) else {
        return MimeDoc::default();
    };
    let mut d = MimeDoc {
        from: people(msg.from()).into_iter().next(),
        sender: people(msg.sender()).into_iter().next(),
        to: people(msg.to()),
        cc: people(msg.cc()),
        bcc: people(msg.bcc()),
        reply_to: people(msg.reply_to()),
        subject: msg.subject().unwrap_or_default().to_owned(),
        message_id: msg.message_id().map(str::to_owned),
        date: msg.date().map(|d| d.to_timestamp()),
        ..Default::default()
    };
    d.in_reply_to = header_value(raw, "In-Reply-To").map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    d.references = header_value(raw, "References").map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    d.importance = importance_of(raw);
    d.sensitivity = header_value(raw, "Sensitivity").map(|v| v.trim().to_owned());
    d.read_receipt_to = header_value(raw, "Disposition-Notification-To").map(|v| v.trim().to_owned());
    // `PidTagTransportMessageHeaders`: every header line CRLF-terminated, no blank line (see `render::transport_headers`).
    d.header_bytes = header_end(raw);
    d.delivery_receipt_to = header_value(raw, "Return-Receipt-To").map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    d.text = msg.body_text(0).map(|c| c.into_owned());
    d.text_converted = d.text.is_some() && msg.text_body().all(|p| p.kind_is_html());
    d.html = msg.body_html(0).filter(|_| msg.html_body().any(|p| p.kind_is_html())).map(|c| c.into_owned());
    // The iTIP calendar part of a meeting message is converted, not kept as an attachment.
    let kinds = part_kinds(&msg);
    d.has_calendar = kinds.iter().any(|(t, s, method)| t == "text" && s == "calendar" && *method);
    let hidden = ex_assist::meeting::hidden_calendar_parts(&kinds);
    for (p, _) in msg.attachments().zip(hidden).filter(|(_, h)| !h) {
        let ct = p
            .content_type()
            .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")))
            .unwrap_or_else(|| "application/octet-stream".into());
        d.attachments.push(Att {
            name: p.attachment_name().unwrap_or_default().to_owned(),
            content_type: ct,
            content_id: p.content_id().map(|c| c.trim_matches(['<', '>']).to_owned()),
            content_location: p.content_location().map(str::to_owned),
            inline: ex_store::mime_class::is_inline_attachment(&msg, &p),
            size: p.decoded_len(),
            data: if with_data { p.decoded().into_owned() } else { Vec::new() },
            pim_id: String::new(),
        });
    }
    // Inline media with a Content-ID that the body classification shows as part of the HTML body (`html_body`) are not in
    // `attachments()`; Exchange lists them as attachments with `IsInline` (and `build` writes them back).
    for p in msg.parts().filter(|p| !p.is_attachment() && p.is_inline() && p.content_id().is_some() && matches!(p.kind(), mail_parser::PartKind::InlineBinary | mail_parser::PartKind::Binary)) {
        let ct = p.content_type().map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream"))).unwrap_or_else(|| "application/octet-stream".into());
        d.attachments.push(Att {
            name: p.attachment_name().unwrap_or_default().to_owned(),
            content_type: ct,
            content_id: p.content_id().map(|c| c.trim_matches(['<', '>']).to_owned()),
            content_location: p.content_location().map(str::to_owned),
            inline: ex_store::mime_class::is_inline_attachment(&msg, &p),
            size: p.decoded_len(),
            data: if with_data { p.decoded().into_owned() } else { Vec::new() },
            pim_id: String::new(),
        });
    }
    d
}

/// The document of a stored item of `class`: a signed or encrypted message has the one attachment `smime.p7m` (every path that
/// makes or resolves attachment ids must use this, the ids are positions). Lab: analysis/live/smime.txt, smime-edit.txt.
pub fn parse_item(raw: &[u8], class: &str, with_data: bool) -> MimeDoc {
    let mut d = parse_doc(raw, with_data);
    if !ex_mapi::smime::is_smime(class) {
        return d;
    }
    let found = MessageParser::default().parse(raw).and_then(|m| ex_mapi::smime::stored(raw, &m));
    let (att, declared) = found.map_or((None, String::new()), |(a, t)| (Some(a), t));
    if let Some(a) = att {
        d.attachments = vec![Att { name: a.name, content_type: a.content_type, size: a.data.len(), data: if with_data { a.data } else { Vec::new() }, ..Default::default() }];
    }
    d.smime = Some(declared);
    d
}

/// [`parse_item`], or what Outlook on the web reads without its S/MIME control (`open`): the body and the attachments the signer
/// wrote.
pub fn parse_opened(raw: &[u8], class: &str, with_data: bool, open: bool) -> MimeDoc {
    let outer = parse_item(raw, class, with_data);
    let Some(content) = outer.smime.as_ref().filter(|_| open).and_then(|_| ex_mapi::smime::opened(raw, class)) else { return outer };
    let d = parse_doc(&content, with_data);
    MimeDoc { header_bytes: outer.header_bytes, outer: Some(Box::new(outer)), ..d }
}

/// The bytes before the empty line that ends the header block.
fn header_end(raw: &[u8]) -> usize {
    raw.windows(4).position(|w| w == b"\r\n\r\n").or_else(|| raw.windows(2).position(|w| w == b"\n\n")).unwrap_or(raw.len())
}

/// (type, subtype, has a `method` parameter) of every attachment of the message.
pub fn part_kinds(msg: &mail_parser::Message<'_>) -> Vec<(String, String, bool)> {
    msg.attachments()
        .map(|p| {
            let ct = p.content_type();
            (ct.map(|c| c.ctype().to_ascii_lowercase()).unwrap_or_default(), ct.and_then(|c| c.subtype()).map(str::to_ascii_lowercase).unwrap_or_default(), ct.and_then(|c| c.attribute("method")).is_some())
        })
        .collect()
}

trait HtmlKind {
    fn kind_is_html(&self) -> bool;
}
impl HtmlKind for mail_parser::MessagePart<'_> {
    fn kind_is_html(&self) -> bool {
        matches!(self.kind(), mail_parser::PartKind::Html)
    }
}

/// `Low` / `Normal` / `High` from `Importance`, `X-Priority` or `Priority` headers.
pub fn importance_of(raw: &[u8]) -> Option<String> {
    if let Some(v) = header_value(raw, "Importance") {
        match v.trim().to_ascii_lowercase().as_str() {
            "high" => return Some("High".into()),
            "low" => return Some("Low".into()),
            "normal" => return Some("Normal".into()),
            _ => {}
        }
    }
    if let Some(v) = header_value(raw, "X-Priority") {
        match v.trim().chars().next() {
            Some('1' | '2') => return Some("High".into()),
            Some('4' | '5') => return Some("Low".into()),
            Some('3') => return Some("Normal".into()),
            _ => {}
        }
    }
    None
}

fn addr(list: &[Person]) -> Address<'static> {
    Address::new_list(
        list.iter()
            .map(|p| {
                if p.name.is_empty() {
                    Address::new_address(None::<String>, p.email.clone())
                } else {
                    Address::new_address(Some(p.name.clone()), p.email.clone())
                }
            })
            .collect(),
    )
}

/// Builds RFC 5322 from the document. `Bcc` is written only when `with_bcc` is set (copies kept by the sender).
/// The content of a signed or encrypted message is written unchanged, the signature covers its bytes
pub fn build(d: &MimeDoc, with_bcc: bool) -> Vec<u8> {
    if let (Some(declared), [a]) = (&d.smime, d.attachments.as_slice())
        && is_smime_content(a)
    {
        let a = ex_mapi::mimeview::Att { name: a.name.clone(), content_type: a.content_type.clone(), data: a.data.clone(), ..Default::default() };
        if let Some(content) = ex_mapi::smime::written(&[a], declared) {
            let mut out = head_of(&build_plain(d, with_bcc));
            out.extend_from_slice(&content);
            return out;
        }
    }
    build_plain(d, with_bcc)
}

/// The lone file of a message with an S/MIME class is its content, and not just a file next to a text (a message damaged by an
/// earlier change).
fn is_smime_content(a: &Att) -> bool {
    let kind = a.content_type.to_ascii_lowercase();
    let signed = |data: &[u8]| header_value(data, "Content-Type").is_some_and(|v| v.trim().to_ascii_lowercase().starts_with("multipart/signed"));
    kind.contains("pkcs7-mime") || a.name.to_ascii_lowercase().ends_with(".p7m") || (kind.starts_with("multipart/") && signed(&a.data))
}

fn build_plain(d: &MimeDoc, with_bcc: bool) -> Vec<u8> {
    let mut b = MessageBuilder::new();
    if let Some(f) = &d.from {
        b = b.from(addr(std::slice::from_ref(f)));
    }
    if let Some(s) = &d.sender {
        b = b.sender(addr(std::slice::from_ref(s)));
    }
    if !d.to.is_empty() {
        b = b.to(addr(&d.to));
    }
    if !d.cc.is_empty() {
        b = b.cc(addr(&d.cc));
    }
    if with_bcc && !d.bcc.is_empty() {
        b = b.bcc(addr(&d.bcc));
    }
    if !d.reply_to.is_empty() {
        b = b.reply_to(addr(&d.reply_to));
    }
    b = b.subject(d.subject.clone());
    if let Some(m) = &d.message_id {
        b = b.message_id(m.trim_matches(['<', '>']).to_owned());
    }
    if let Some(m) = &d.in_reply_to {
        b = b.in_reply_to(m.trim_matches(['<', '>']).to_owned());
    }
    if let Some(m) = &d.references {
        let ids: Vec<String> = m.split_whitespace().map(|s| s.trim_matches(['<', '>']).to_owned()).collect();
        if !ids.is_empty() {
            b = b.references(ids);
        }
    }
    if let Some(t) = d.date {
        b = b.date(t);
    }
    if let Some(i) = &d.importance {
        b = b.header("Importance", mail_builder::headers::text::Text::new(i.to_ascii_lowercase()));
    }
    if let Some(i) = &d.sensitivity {
        b = b.header("Sensitivity", mail_builder::headers::text::Text::new(i.clone()));
    }
    if let Some(i) = &d.read_receipt_to {
        b = b.header("Disposition-Notification-To", mail_builder::headers::text::Text::new(i.clone()));
    }
    if let Some(i) = &d.delivery_receipt_to {
        b = b.header("Return-Receipt-To", mail_builder::headers::text::Text::new(i.clone()));
    }
    for (k, v) in &d.extra_headers {
        if is_safe_header_name(k) {
            b = b.header(k.clone(), mail_builder::headers::text::Text::new(v.clone()));
        }
    }
    match (&d.text, &d.html) {
        (Some(t), Some(h)) => b = b.text_body(t.clone()).html_body(h.clone()),
        (Some(t), None) => b = b.text_body(t.clone()),
        (None, Some(h)) => b = b.html_body(h.clone()),
        (None, None) => b = b.text_body(String::new()),
    }
    for a in &d.attachments {
        // A `multipart/*` type (`smime.p7m` next to other files) would make the file's bytes parts of this message.
        let ct = match a.content_type.to_ascii_lowercase() {
            t if t.is_empty() => "application/octet-stream".to_owned(),
            t if t.starts_with("multipart/") => "application/pkcs7-mime".to_owned(),
            _ => a.content_type.clone(),
        };
        match (&a.content_id, a.inline) {
            (Some(cid), true) => {
                // An inline part keeps its file name (`Content-Disposition: inline; filename=`).
                let mut part = mail_builder::mime::MimePart::new(ct, a.data.clone())
                    .header("Content-Disposition", mail_builder::headers::content_type::ContentType::new("inline").attribute("filename", a.name.clone()))
                    .cid(cid.clone());
                if a.name.is_empty() {
                    part = mail_builder::mime::MimePart::new(a.content_type.clone(), a.data.clone()).inline().cid(cid.clone());
                }
                b.attachments.get_or_insert_with(Vec::new).push(part);
            }
            _ => {
                let name = if a.name.is_empty() { "attachment".to_owned() } else { a.name.clone() };
                b = b.attachment(ct, name, a.data.clone());
            }
        }
    }
    b.write_to_vec().unwrap_or_default()
}

fn is_safe_header_name(k: &str) -> bool {
    !k.is_empty() && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') && !k.eq_ignore_ascii_case("bcc")
}

/// The header block of [`build`] without the content fields: what a MIME entity is put under.
pub fn build_head(d: &MimeDoc) -> Vec<u8> {
    head_of(&build_plain(d, true))
}

fn head_of(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut keep = false;
    for line in split_headers(raw).0.split_inclusive(|b| *b == b'\n') {
        if !line.starts_with(b" ") && !line.starts_with(b"\t") {
            let l = line.to_ascii_lowercase();
            keep = !l.starts_with(b"content-") && !l.starts_with(b"mime-version:") && !line.trim_ascii().is_empty();
        }
        if keep {
            out.extend_from_slice(line);
        }
    }
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// Splits a message into (header block without the blank line, rest including the blank line).
fn split_headers(raw: &[u8]) -> (&[u8], &[u8]) {
    let mut i = 0;
    while i < raw.len() {
        let line_end = raw[i..].iter().position(|&b| b == b'\n').map_or(raw.len(), |p| i + p + 1);
        let line = &raw[i..line_end];
        if line == b"\n" || line == b"\r\n" {
            return (&raw[..i], &raw[i..]);
        }
        i = line_end;
    }
    (raw, &[])
}

/// Unfolded header fields as (name, value) pairs.
fn header_fields(raw: &[u8]) -> Vec<(String, String)> {
    let (head, _) = split_headers(raw);
    let text = String::from_utf8_lossy(head);
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r');
        if line.starts_with([' ', '\t']) {
            if let Some(last) = out.last_mut() {
                last.1.push(' ');
                last.1.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once(':') {
            out.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    out
}

/// First value of a header (unfolded, not RFC 2047 decoded).
pub fn header_value(raw: &[u8], name: &str) -> Option<String> {
    header_fields(raw).into_iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}

/// All headers as stored, for `InternetMessageHeaders` ([`shown_headers`]).
pub fn all_headers(raw: &[u8]) -> Vec<(String, String)> {
    header_fields(raw)
}

/// The headers as `InternetMessageHeaders` shows them (lab: tests/live/internet_headers_probe.py): address headers have no
/// text value and are left out, as is an empty header; encoded words are decoded, except in the headers of plain ASCII
/// text; `Content-Type` and `Content-Disposition` lose their parameters; headers of one name stand together.
pub fn shown_headers(hs: Vec<(String, String)>) -> Vec<(String, String)> {
    const ADDRESS: &[&str] = &[
        "Resent-From", "Resent-Cc", "Resent-Bcc", "Resent-Sender", "From", "Return-Receipt-To", "Cc", "Bcc", "X-MS-Exchange-Organization-BCC",
        "X-MS-Exchange-CrossPremises-BCC", "Sender", "Resent-To", "Resent-Reply-To", "Disposition-Notification-To", "To", "Reply-To",
    ];
    // Without Thread-Topic, which the lab decodes.
    const ASCII: &[&str] = &[
        "Message-ID", "X-Mailer", "Summary", "X-Priority", "Precedence", "List-Unsubscribe", "Rr", "Content-Location", "Content-Language",
        "Content-MD5", "Newsgroups", "Importance", "Content-Class", "List-Help", "AdHoc", "Content-Base", "NNTP-Posting-Host", "Lines", "Bytes",
        "Content-ID", "Followup-To", "Resent-Message-ID", "X-OriginalArrivalTime", "X-MSMail-Priority", "Thread-Index", "Organization",
        "Content-Transfer-Encoding", "Encoding", "Apparently-To", "Approved", "X-Notes-Item", "Path", "References", "X-MS-TNEF-Correlator",
        "Supersedes", "Keywords", "Control", "In-Reply-To", "List-Subscribe", "Encrypted", "X-MS-Has-Attach", "MIME-Version", "Article",
        "Distribution", "Xref", "X-MimeOLE", "Sensitivity", "Priority",
    ];
    let is = |list: &[&str], k: &str| list.iter().any(|n| n.eq_ignore_ascii_case(k));
    let mut place: HashMap<String, usize> = HashMap::new();
    let mut groups: Vec<Vec<(String, String)>> = Vec::new();
    for (k, v) in hs {
        if is(ADDRESS, &k) {
            continue;
        }
        let v = if is(&["Content-Type", "Content-Disposition"], &k) {
            v.split(';').next().unwrap_or_default().trim().to_owned()
        } else if v.contains("=?") && !is(ASCII, &k) {
            mail_parser::HeaderForm::Text.parse(v.as_bytes()).value().as_text().map(str::to_owned).unwrap_or(v)
        } else {
            v
        };
        if v.is_empty() {
            continue;
        }
        let at = *place.entry(k.clone()).or_insert(groups.len());
        if at == groups.len() {
            groups.push(Vec::new());
        }
        groups[at].push((k, v));
    }
    groups.concat()
}

/// Removes every occurrence of a header field (including folded continuation lines).
#[cfg(test)]
pub fn strip_header(raw: &[u8], name: &str) -> Vec<u8> {
    let (head, rest) = split_headers(raw);
    let mut out = Vec::with_capacity(raw.len());
    let mut skipping = false;
    for line in head.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b" ") || line.starts_with(b"\t") {
            if skipping {
                continue;
            }
        } else {
            let key = line.iter().position(|&b| b == b':').map(|p| &line[..p]);
            skipping = key.is_some_and(|k| k.trim_ascii().eq_ignore_ascii_case(name.as_bytes()));
            if skipping {
                continue;
            }
        }
        out.extend_from_slice(line);
    }
    out.extend_from_slice(rest);
    out
}

/// Prepends header lines (each without line ending).
pub fn prepend_headers(raw: &[u8], lines: &[String]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 128);
    for l in lines {
        out.extend_from_slice(l.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(raw);
    out
}

pub fn html_to_text(html: &str) -> String {
    html2text::from_read(html.as_bytes(), 78).unwrap_or_else(|_| html.to_owned())
}

/// A text body asked for as HTML. Lab (`GetItem` with `BodyType="HTML"`): the style markup carries LF line breaks
/// after `.EmailQuote` and before the closing comment, everything else ends its lines with CRLF.
pub fn text_to_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 512);
    out.push_str("<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\r\n");
    out.push_str("<meta name=\"Generator\" content=\"Microsoft Exchange Server\">\r\n");
    out.push_str("<!-- converted from text -->\r\n");
    out.push_str("<style><!-- .EmailQuote\n{ margin-left: 1pt; padding-left: 4pt; border-left: #800000 2px solid; }\n --></style></head>\r\n");
    out.push_str("<body>\r\n");
    out.push_str("<font size=\"2\"><span style=\"font-size:10pt;\"><div class=\"PlainText\">");
    if text.is_empty() {
        // HtmlFormatOutput.StartBlockContainer: an empty block holds a no-break space.
        out.push('\u{a0}');
    }
    let mut cr = false;
    for c in text.chars() {
        match c {
            '\r' => cr = true,
            '\n' => {
                out.push_str("<br>\r\n");
                cr = false;
            }
            _ => {
                if cr {
                    out.push_str("<br>\r\n");
                    cr = false;
                }
                match c {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '"' => out.push_str("&quot;"),
                    '\u{a0}' => out.push_str("&nbsp;"),
                    c => out.push(c),
                }
            }
        }
    }
    if cr {
        out.push_str("<br>\r\n");
    }
    out.push_str("</div></span></font>\r\n</body>\r\n</html>\r\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_and_parse_roundtrip() {
        let d = MimeDoc {
            from: Some(Person { name: "Alice".into(), email: "alice@example.com".into() }),
            to: vec![Person { name: String::new(), email: "bob@example.com".into() }],
            subject: "Hello".into(),
            text: Some("Hi Bob".into()),
            attachments: vec![Att { name: "a.txt".into(), content_type: "text/plain".into(), size: 4, data: b"data".to_vec(), ..Default::default() }],
            ..Default::default()
        };
        let raw = build(&d, false);
        let p = parse_doc(&raw, true);
        assert_eq!(p.subject, "Hello");
        assert_eq!(p.to[0].email, "bob@example.com");
        assert_eq!(p.attachments.len(), 1);
        assert_eq!(p.attachments[0].data, b"data");
        assert!(p.text.unwrap().contains("Hi Bob"));
    }

    #[test]
    fn header_ops() {
        let raw = b"From: a@b\r\nBcc: x@y,\r\n z@y\r\nSubject: s\r\n\r\nbody";
        assert_eq!(header_value(raw, "subject").as_deref(), Some("s"));
        let s = strip_header(raw, "Bcc");
        assert_eq!(s, b"From: a@b\r\nSubject: s\r\n\r\nbody");
    }

    #[test]
    fn text_body_as_html_is_the_exchange_wrapper() {
        // Lab (GetItem BodyType="HTML" of a text body "body number 0").
        let expected = "<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\r\n\
<meta name=\"Generator\" content=\"Microsoft Exchange Server\">\r\n\
<!-- converted from text -->\r\n\
<style><!-- .EmailQuote\n{ margin-left: 1pt; padding-left: 4pt; border-left: #800000 2px solid; }\n --></style></head>\r\n\
<body>\r\n\
<font size=\"2\"><span style=\"font-size:10pt;\"><div class=\"PlainText\">body number 0</div></span></font>\r\n\
</body>\r\n\
</html>\r\n";
        assert_eq!(text_to_html("body number 0"), expected);
        assert!(text_to_html("a\r\nb").contains("<div class=\"PlainText\">a<br>\r\nb</div>"));
    }
}

/// Misplaced content inside a table (text, `div`, `b` between its rows) makes html5ever log "foster parenting not
/// implemented" although it does the insertion: the content is moved in front of the table, as the HTML standard and
/// browsers do. No text is lost, it is only not where a reader of the source expects it.
#[cfg(test)]
mod html_text_tests {
    use super::html_to_text;

    #[test]
    fn text_misplaced_in_a_table_is_kept_before_the_table() {
        let t = html_to_text("<table><tr><td>cell</td></tr>stray text<tr><td>c2</td></tr></table><p>after</p>");
        for w in ["stray text", "cell", "c2", "after"] {
            assert!(t.contains(w), "{w} lost in {t:?}");
        }
        assert!(t.find("stray text") < t.find("cell"), "foster parented text comes before the table: {t:?}");
        assert!(t.find("c2") < t.find("after"));
        let t = html_to_text("<table>before<tr><td>X</td></tr></table>");
        assert!(t.contains("before") && t.contains('X'), "{t:?}");
        let t = html_to_text("<table><tr><td>A</td></tr><div>in div</div><b>bold</b></table>");
        assert!(t.contains("in div") && t.contains("bold") && t.contains('A'), "{t:?}");
        let t = html_to_text("<table><tbody>loose<tr><td>a</td><td>b</td></tr></tbody></table>");
        assert!(t.contains("loose") && t.contains('a') && t.contains('b'), "{t:?}");
    }
}
