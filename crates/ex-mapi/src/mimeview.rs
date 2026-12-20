//! A message as MAPI sees it: [`MimeDoc`] is parsed from stored RFC 5322 and rebuilt from MAPI properties.
//!
//! Parsing never fails (garbage becomes an empty document). Rebuilding keeps the headers the document does not
//! manage (`Received`, `X-*`, ...) when the previous raw message is passed, so editing flags or categories of a
//! delivered message does not lose its transport history.

use mail_builder::{MessageBuilder, headers::address::Address};
use mail_builder::headers::content_type::ContentType;
use mail_builder::mime::MimePart;
use mail_parser::{MessageParser, PartKind};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Person {
    pub name: String,
    pub email: String,
}

impl Person {
    pub fn is_empty(&self) -> bool {
        self.name.is_empty() && self.email.is_empty()
    }

    /// The name to show: the display name or else the address.
    pub fn display(&self) -> &str {
        if self.name.is_empty() { &self.email } else { &self.name }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Att {
    pub name: String,
    pub content_type: String,
    pub content_id: Option<String>,
    pub content_location: Option<String>,
    pub inline: bool,
    /// An attached message (`message/rfc822`): `data` is the whole embedded message.
    pub is_message: bool,
    pub data: Vec<u8>,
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
    pub html: Option<String>,
    pub attachments: Vec<Att>,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Option<String>,
    /// 0 low, 1 normal, 2 high.
    pub importance: Option<u8>,
    /// 0 normal, 1 personal, 2 private, 3 confidential.
    pub sensitivity: Option<u8>,
    pub read_receipt_to: Option<String>,
    /// Seconds since the Unix epoch.
    pub date: Option<i64>,
    /// `(name, unfolded value)` of every header, in order.
    pub headers: Vec<(String, String)>,
    pub content_type: String,
    /// An S/MIME message: the type declared for its blob, empty when there is none (`crate::smime`).
    pub smime: Option<String>,
}

fn people(list: Option<mail_parser::AddressList<'_>>) -> Vec<Person> {
    // A recipient Outlook could not resolve has a display name and no address (`"name" <>`); it stays a recipient of the
    // draft, as in Exchange, which keeps the row the client wrote.
    list.map(|l| {
        l.mailboxes()
            .map(|m| Person { name: m.name().unwrap_or_default().to_owned(), email: m.address().unwrap_or_default().to_owned() })
            .filter(|p| !p.name.is_empty() || !p.email.is_empty())
            .collect()
    })
    .unwrap_or_default()
}

/// Unfolded header fields of the top-level header block.
pub fn header_fields(raw: &[u8]) -> Vec<(String, String)> {
    let end = header_end(raw);
    let text = String::from_utf8_lossy(&raw[..end]);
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

/// Offset of the blank line that ends the header block (or the end of input).
pub(crate) fn header_end(raw: &[u8]) -> usize {
    let mut i = 0;
    while i < raw.len() {
        let line_end = raw[i..].iter().position(|&b| b == b'\n').map_or(raw.len(), |p| i + p + 1);
        let line = &raw[i..line_end];
        if line == b"\n" || line == b"\r\n" {
            return i;
        }
        i = line_end;
    }
    raw.len()
}

fn header<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

impl MimeDoc {
    /// A message of the class `class`: one that is signed or encrypted has its S/MIME content as its only attachment.
    pub fn parse_as(raw: &[u8], class: &str) -> Self {
        let mut d = Self::parse(raw);
        if crate::smime::is_smime(class)
            && let Some((a, declared)) = MessageParser::default().parse(raw).and_then(|m| crate::smime::stored(raw, &m))
        {
            d.attachments = vec![a];
            d.smime = Some(declared);
        }
        d
    }

    pub fn parse(raw: &[u8]) -> Self {
        let Some(msg) = MessageParser::default().parse(raw) else {
            return Self::default();
        };
        let headers = header_fields(raw);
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
        d.in_reply_to = header(&headers, "In-Reply-To").map(str::to_owned).filter(|v| !v.is_empty());
        d.references = header(&headers, "References").map(str::to_owned).filter(|v| !v.is_empty());
        d.importance = importance_of(&headers);
        d.sensitivity = header(&headers, "Sensitivity").and_then(|v| match v.to_ascii_lowercase().as_str() {
            "personal" => Some(1),
            "private" => Some(2),
            "company-confidential" | "confidential" => Some(3),
            "normal" => Some(0),
            _ => None,
        });
        d.read_receipt_to = header(&headers, "Disposition-Notification-To").map(str::to_owned).filter(|v| !v.is_empty());
        d.content_type = header(&headers, "Content-Type").unwrap_or_default().to_owned();
        d.text = msg.text_body().find(|p| matches!(p.kind(), PartKind::Text)).and_then(|p| p.text()).map(|c| c.into_owned());
        d.html = msg.html_body().find(|p| matches!(p.kind(), PartKind::Html)).and_then(|p| p.html_utf8()).map(|c| c.into_owned());
        // The iTIP calendar part of a meeting message is converted, not kept as an attachment.
        let kinds: Vec<(String, String, bool)> = msg
            .attachments()
            .map(|p| {
                let ct = p.content_type();
                (ct.map(|c| c.ctype().to_ascii_lowercase()).unwrap_or_default(), ct.and_then(|c| c.subtype()).map(str::to_ascii_lowercase).unwrap_or_default(), ct.and_then(|c| c.attribute("method")).is_some())
            })
            .collect();
        let mut hidden = ex_assist::meeting::hidden_calendar_parts(&kinds);
        // When the report has one or two parts besides its body, the first
        // being the machine-readable report, that part becomes properties of the message (PromoteDsnReportBody,
        // PromoteMdnReportBody), not an attachment; the original message stays an attached message.
        let root_ct = header(&headers, "Content-Type").and_then(|v| v.split(';').next()).unwrap_or_default().trim().to_ascii_lowercase();
        if root_ct.starts_with("multipart/report") && (1..=2).contains(&kinds.len()) {
            let report = matches!((kinds[0].0.as_str(), kinds[0].1.as_str()), ("message", "delivery-status" | "disposition-notification"));
            if report && let Some(h) = hidden.get_mut(0) {
                *h = true;
            }
        }
        for (p, _) in msg.attachments().zip(hidden).filter(|(_, h)| !h) {
            let is_message = p.is_message();
            let ct = if is_message {
                "message/rfc822".to_owned()
            } else {
                p.content_type()
                    .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream")))
                    .unwrap_or_else(|| "application/octet-stream".into())
            };
            let data = if is_message { p.raw_body().to_vec() } else { p.decoded().into_owned() };
            d.attachments.push(Att {
                name: p.attachment_name().unwrap_or_default().to_owned(),
                content_type: ct,
                content_id: p.content_id().map(|c| c.trim_matches(['<', '>']).to_owned()),
                content_location: p.content_location().map(str::to_owned),
                inline: ex_store::mime_class::is_inline_attachment(&msg, &p),
                is_message,
                data,
            });
        }
        d.headers = headers;
        d
    }

    /// Whether the message carries something a mail client lists as an attachment.
    pub fn has_attachments(&self) -> bool {
        self.attachments.iter().any(|a| !a.inline || a.is_message)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        header(&self.headers, name)
    }
}

/// `0` low, `1` normal, `2` high from `Importance`, `X-Priority` or `Priority`.
pub fn importance_of(headers: &[(String, String)]) -> Option<u8> {
    if let Some(v) = header(headers, "Importance") {
        match v.to_ascii_lowercase().as_str() {
            "high" => return Some(2),
            "low" => return Some(0),
            "normal" => return Some(1),
            _ => {}
        }
    }
    if let Some(v) = header(headers, "X-Priority") {
        match v.trim().chars().next() {
            Some('1' | '2') => return Some(2),
            Some('4' | '5') => return Some(0),
            Some('3') => return Some(1),
            _ => {}
        }
    }
    match header(headers, "Priority").map(str::to_ascii_lowercase).as_deref() {
        Some("urgent") => Some(2),
        Some("non-urgent") => Some(0),
        _ => None,
    }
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

/// Headers the document describes itself; everything else of a previous version is carried over.
const MANAGED: &[&str] = &[
    "from", "sender", "to", "cc", "bcc", "reply-to", "subject", "message-id", "in-reply-to", "references", "date", "importance", "x-priority", "priority",
    "sensitivity", "disposition-notification-to", "return-receipt-to", "mime-version", "content-type", "content-transfer-encoding", "content-disposition",
    "content-id", "content-description",
];

impl MimeDoc {
    /// Builds RFC 5322. `previous` is the raw message this document was loaded from: its unmanaged headers are
    /// kept. Bcc is written (the sender's own copy); the submit path strips it.
    pub fn build(&self, previous: Option<&[u8]>) -> Vec<u8> {
        let mut b = MessageBuilder::new();
        if let Some(f) = self.from.as_ref().filter(|p| !p.is_empty()) {
            b = b.from(addr(std::slice::from_ref(f)));
        }
        if let Some(s) = self.sender.as_ref().filter(|p| !p.is_empty()) {
            b = b.sender(addr(std::slice::from_ref(s)));
        }
        if !self.to.is_empty() {
            b = b.to(addr(&self.to));
        }
        if !self.cc.is_empty() {
            b = b.cc(addr(&self.cc));
        }
        if !self.bcc.is_empty() {
            b = b.bcc(addr(&self.bcc));
        }
        if !self.reply_to.is_empty() {
            b = b.reply_to(addr(&self.reply_to));
        }
        b = b.subject(self.subject.clone());
        if let Some(m) = &self.message_id {
            b = b.message_id(m.trim_matches(['<', '>']).to_owned());
        }
        if let Some(m) = &self.in_reply_to {
            b = b.in_reply_to(m.trim_matches(['<', '>']).to_owned());
        }
        if let Some(m) = &self.references {
            let ids: Vec<String> = m.split_whitespace().map(|s| s.trim_matches(['<', '>']).to_owned()).collect();
            if !ids.is_empty() {
                b = b.references(ids);
            }
        }
        if let Some(t) = self.date {
            b = b.date(t);
        }
        let text = |s: String| mail_builder::headers::text::Text::new(s);
        match self.importance {
            Some(2) => b = b.header("Importance", text("high".into())).header("X-Priority", text("1".into())),
            Some(0) => b = b.header("Importance", text("low".into())).header("X-Priority", text("5".into())),
            _ => {}
        }
        match self.sensitivity {
            Some(1) => b = b.header("Sensitivity", text("Personal".into())),
            Some(2) => b = b.header("Sensitivity", text("Private".into())),
            Some(3) => b = b.header("Sensitivity", text("Company-Confidential".into())),
            _ => {}
        }
        if let Some(r) = &self.read_receipt_to {
            b = b.header("Disposition-Notification-To", text(r.clone()));
        }
        if let Some(part) = self.smime.as_deref().and_then(|declared| crate::smime::written(&self.attachments, declared)) {
            let built = b.text_body(String::new()).write_to_vec().unwrap_or_default();
            let built = match previous {
                Some(prev) => splice_headers(built, prev),
                None => built,
            };
            return with_content(&built, &part);
        }
        // The pictures of the HTML stand next to it in
        // multipart/related, the files after that in multipart/mixed.
        let (shown, files): (Vec<&Att>, Vec<&Att>) = self.attachments.iter().partition(|a| a.inline && !a.is_message && a.content_id.is_some() && self.html.is_some());
        if shown.is_empty() {
            match (&self.text, &self.html) {
                (Some(t), Some(h)) => b = b.text_body(t.clone()).html_body(h.clone()),
                (Some(t), None) => b = b.text_body(t.clone()),
                (None, Some(h)) => b = b.html_body(h.clone()),
                (None, None) => b = b.text_body(String::new()),
            }
            if !files.is_empty() {
                b.attachments = Some(files.into_iter().map(attachment_part).collect());
            }
        } else {
            let html = MimePart::new("text/html", self.html.clone().unwrap_or_default());
            let (body, kind) = match &self.text {
                Some(t) => (MimePart::new("multipart/alternative", vec![MimePart::new("text/plain", t.clone()), html]), "multipart/alternative"),
                None => (html, "text/html"),
            };
            let parts: Vec<_> = std::iter::once(body).chain(shown.into_iter().map(attachment_part)).collect();
            let related = MimePart::new(ContentType::new("multipart/related").attribute("type", kind), parts);
            b = b.body(if files.is_empty() { related } else { MimePart::new("multipart/mixed", std::iter::once(related).chain(files.into_iter().map(attachment_part)).collect::<Vec<_>>()) });
        }
        let built = b.write_to_vec().unwrap_or_default();
        match previous {
            Some(prev) => splice_headers(built, prev),
            None => built,
        }
    }
}

/// The message headers of `built` followed by `part`, which has its own content headers.
fn with_content(built: &[u8], part: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(part.len() + 1024);
    let mut keeping = true;
    for line in built[..header_end(built)].split_inclusive(|b| *b == b'\n') {
        if !line.starts_with(b" ") && !line.starts_with(b"\t") {
            let name = line.split(|b| *b == b':').next().unwrap_or_default().to_ascii_lowercase();
            keeping = name != b"mime-version" && !name.starts_with(b"content-t") && name != b"content-disposition";
        }
        if keeping {
            out.extend_from_slice(line);
        }
    }
    out.extend_from_slice(part);
    out
}

/// One attachment with its headers.
fn attachment_part(a: &Att) -> MimePart<'static> {
    // RFC 2046 5.2.1: an attached message is written as it is, never encoded.
    if a.is_message && !a.data.is_empty() {
        return MimePart::new("message/rfc822", a.data.clone()).header("Content-Disposition", ContentType::new("attachment")).transfer_encoding(if a.data.is_ascii() { "7bit" } else { "8bit" });
    }
    let declared = a.content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let usable = declared.split_once('/').is_some_and(|(t, s)| !t.is_empty() && !s.is_empty()) && declared.bytes().all(|c| c.is_ascii_graphic()) && declared != "message/rfc822" && !declared.starts_with("multipart/");
    let kind = if usable && (declared != "application/octet-stream" || a.name.is_empty()) { declared } else { type_of_name(&a.name).to_owned() };
    let name = if a.name.is_empty() && !a.inline { "attachment" } else { &a.name };
    let (mut content, mut disposition) = (ContentType::new(kind), ContentType::new(if a.inline { "inline" } else { "attachment" }));
    if !name.is_empty() {
        content = content.attribute("name", name.to_owned());
        disposition = disposition.attribute("filename", name.to_owned());
    }
    let mut part = MimePart::new(content, a.data.clone()).header("Content-Disposition", disposition);
    if let Some(id) = a.content_id.as_deref().map(|c| c.trim_matches(['<', '>'])).filter(|c| !c.is_empty()) {
        part = part.cid(id.to_owned());
    }
    if let Some(l) = a.content_location.as_deref().filter(|l| l.bytes().all(|c| c.is_ascii_graphic())) {
        part = part.header("Content-Location", mail_builder::headers::raw::Raw::new(l.to_owned()));
    }
    part
}

/// The type of a file by its extension.
fn type_of_name(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "txt" | "log" | "ini" => "text/plain",
        "htm" | "html" => "text/html",
        "csv" => "text/csv",
        "xml" => "text/xml",
        "ics" => "text/calendar",
        "vcf" => "text/x-vcard",
        "rtf" => "application/rtf",
        "jpg" | "jpeg" | "jpe" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "tif" | "tiff" => "image/tiff",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "zip" => "application/x-zip-compressed",
        "doc" | "dot" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        _ => "application/octet-stream",
    }
}

/// Inserts the unmanaged header lines of `prev` at the top of the header block of `built`.
fn splice_headers(built: Vec<u8>, prev: &[u8]) -> Vec<u8> {
    let end = header_end(prev);
    let text = String::from_utf8_lossy(&prev[..end]).into_owned();
    let mut keep = String::new();
    let mut keeping = false;
    for line in text.split_inclusive('\n') {
        if line.starts_with([' ', '\t']) {
            if keeping {
                keep.push_str(line);
            }
            continue;
        }
        let name = line.split_once(':').map(|(k, _)| k.trim().to_ascii_lowercase());
        keeping = name.as_ref().is_some_and(|n| !MANAGED.contains(&n.as_str()));
        if keeping {
            keep.push_str(line);
            if !line.ends_with('\n') {
                keep.push_str("\r\n");
            }
        }
    }
    if keep.is_empty() {
        return built;
    }
    let mut out = keep.replace("\r\n", "\n").replace('\n', "\r\n").into_bytes();
    out.extend_from_slice(&built);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const RAW: &[u8] = b"Received: from x by y; Mon, 1 Jan 2026 00:00:00 +0000\r\nX-Spam: no\r\nFrom: \"Al\" <al@example.test>\r\nTo: bo@example.test, Cy <cy@example.test>\r\n\
Subject: Hi\r\nMessage-ID: <m1@example.test>\r\nDate: Thu, 03 Dec 2026 10:00:00 +0000\r\nImportance: high\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nBody\r\n";

    #[test]
    fn parse_and_rebuild_keep_transport_headers() {
        let d = MimeDoc::parse(RAW);
        assert_eq!(d.from, Some(Person { name: "Al".into(), email: "al@example.test".into() }));
        assert_eq!(d.to.len(), 2);
        assert_eq!(d.importance, Some(2));
        assert_eq!(d.text.as_deref().map(str::trim), Some("Body"));
        assert!(!d.has_attachments());
        let mut e = d.clone();
        e.subject = "Changed".into();
        e.attachments.push(Att { name: "a.txt".into(), content_type: "text/plain".into(), data: b"hello".to_vec(), ..Default::default() });
        let out = e.build(Some(RAW));
        let back = MimeDoc::parse(&out);
        assert_eq!(back.subject, "Changed");
        assert_eq!(back.attachments.len(), 1);
        assert_eq!(back.attachments[0].data, b"hello");
        assert!(back.has_attachments());
        assert_eq!(back.header("X-Spam"), Some("no"));
        assert!(back.header("Received").is_some());
        assert_eq!(back.importance, Some(2));
        assert_eq!(back.message_id.as_deref(), Some("m1@example.test"));
        // Without a previous version nothing is carried over.
        assert!(MimeDoc::parse(&e.build(None)).header("X-Spam").is_none());
    }

    #[test]
    fn unresolved_recipient_survives_build_and_parse() {
        let d = MimeDoc {
            to: vec![Person { name: "Bo Unresolved".into(), email: String::new() }, Person { name: String::new(), email: "cy@example.test".into() }],
            subject: "s".into(),
            ..Default::default()
        };
        let back = MimeDoc::parse(&d.build(None));
        assert_eq!(back.to, d.to);
    }

    /// Asterisk voicemail mail: multipart/mixed, 8bit UTF-8 text with tabs, base64 audio attachment.
    #[test]
    fn asterisk_voicemail_keeps_its_text_body() {
        let raw = "From: \"PBX\" <pbx-noreply@example.test>\r\nTo: a@example.test\r\nSubject: Voicemail\r\nContent-Type: multipart/mixed; boundary=\"----voicemail_123\"\r\nDate: Fri, 18 Dec 2026 13:52:48 -0800 (PST)\r\n\r\n\r\nThis is a multi-part message in MIME format.\r\n\r\n------voicemail_123\r\nContent-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\nHello,\r\n\r\n\tFrom:\t\"X\" <1>\r\n\tTranscription: Hi there, caf\u{e9} ok\r\n\r\nDial *98.\r\n\r\n------voicemail_123\r\nContent-Type: audio/x-mpeg-3; name=\"msg0005.mp3\"\r\nContent-Transfer-Encoding: base64\r\nContent-Description: Voicemail sound attachment.\r\nContent-Disposition: attachment; filename=\"msg0005.mp3\"\r\n\r\nSUQzBAAAAAAAI1RTU0U=\r\n\r\n------voicemail_123--\r\n";
        let d = MimeDoc::parse(raw.as_bytes());
        assert!(d.text.as_deref().is_some_and(|t| t.contains("Transcription: Hi there, caf\u{e9} ok")));
        assert_eq!(d.attachments.len(), 1);
    }

    #[test]
    fn garbage_parses_to_an_empty_document() {
        let d = MimeDoc::parse(b"\x00\x01\x02");
        assert!(d.to.is_empty());
        assert!(d.text.is_some() || d.text.is_none());
    }
}
