//! Writing mail, shaped like Microsoft Graph: drafts (`POST /me/messages`, `PATCH` of a draft), answers
//! (`createReply`, `createReplyAll`, `createForward`), attachments of a draft and sending (`POST .../send`,
//! `POST /me/sendMail`).
//!
//! A draft is a MIME message in the mailbox's Drafts folder with the draft and read flags, as EWS `CreateItem`
//! (`SaveOnly`) stores one, so every other client of the mailbox sees it. Sending hands the message to
//! `ex_smtp::submit`, the path EWS `CreateItem`/`SendItem`, ActiveSync `SendMail` and SMTP submission use (send-as
//! check, local delivery, the outbound queue, `MaxSendSize`), and files the copy it returns in Sent Items as EWS's
//! `SendAndSaveCopy` does; the draft is then removed.
//!
//! The HTML a user writes is kept as written; what `GET` shows of a draft goes through the same HTML filter as any
//! message (`messages::full_json`). Images of the draft itself reach the editor as `data:` URIs and are turned back
//! into `cid:` references when the body is saved again ([`uninline_images`]).

use crate::api::{self, error, ok_json};
use crate::messages::{self, Addr, content_type_of, find, mutation_error, not_found, people};
use axum::{
    body::Body,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use ex_http::AppState;
use ex_store::{Account, Flags, FolderRole, Item};
use mail_parser::{Message, MessageParser, PartKind};
use serde_json::{Map, Value, json};

/// Characters of a subject (Exchange's `PidTagSubject` limit as OWA enforces it).
const MAX_SUBJECT_CHARS: usize = 255;
/// Characters of a recipient's display name and of an attachment's name.
const MAX_NAME_CHARS: usize = 256;
/// Bytes of an e-mail address (RFC 5321: 64 local part + @ + 255 domain).
const MAX_ADDRESS_LEN: usize = 320;
/// Attachments a draft may carry.
const MAX_ATTACHMENTS: usize = 250;
/// Recipients of one message when the organization sets no `MaxRecipientEnvelopeLimit` (Unlimited).
const MAX_RECIPIENTS_UNLIMITED: usize = 5000;
/// Characters of a `comment` of `createReply` / `createForward`.
const MAX_COMMENT_CHARS: usize = 1 << 20;
/// Key in a draft's JSON properties naming the message it answers (`{"id": .., "verb": ..}`); the original is marked
/// replied to / forwarded when the draft is sent. Not a MAPI property: no other client reads it.
const ANSWERS_KEY: &str = "webmailAnswers";
/// `PidTagOriginatorDeliveryReportRequested`: Exchange creates it, false, with every message a client writes
/// (`MessageItem.Create`); EWS does the same (`ex_ews::send::mark_originated`).
const ORIGINATOR_DELIVERY_REPORT: u32 = 0x0023_000B;
/// `PidTagReadReceiptRequested`.
const READ_RECEIPT_REQUESTED: u32 = 0x0029_000B;

// ---------------------------------------------------------------------------------------------- limits

struct Limits {
    /// Largest message (raw MIME) that may be sent: `min(receive connector MaxMessageSize, the submitter's
    /// MaxSendSize, else TransportConfig.MaxSendSize)`, the bound `ex_smtp::submit` checks.
    message: usize,
    /// Recipients of one message (`TransportConfig.MaxRecipientEnvelopeLimit`, 500 by default).
    recipients: usize,
}

impl Limits {
    /// Largest JSON request that can carry such a message (base64 grows content by a third; JSON escapes of HTML
    /// can double it).
    fn request(&self) -> usize {
        self.message.saturating_mul(2).saturating_add(64 << 10)
    }
}

async fn limits(state: &AppState, actor: &Account) -> Limits {
    let cfg = ex_directory::transport::config::load(&state.store).await.unwrap_or_default();
    // A directory that cannot be read leaves the organization's: `ex_smtp::submit` judges the message again.
    let own = ex_http::directory(state).snapshot().await.ok().and_then(|s| s.mailbox_limits(actor.id).max_send);
    let send = own.or(cfg.max_send_size).map_or(usize::MAX, |n| usize::try_from(n).unwrap_or(usize::MAX));
    Limits {
        message: ex_smtp::Limits::default().max_message_size.min(send),
        recipients: cfg.max_recipient_envelope_limit.map_or(MAX_RECIPIENTS_UNLIMITED, |n| (n as usize).min(MAX_RECIPIENTS_UNLIMITED)),
    }
}

async fn read_json(body: Body, cap: usize) -> Result<Map<String, Value>, Response> {
    let Ok(bytes) = axum::body::to_bytes(body, cap).await else {
        return Err(error(StatusCode::PAYLOAD_TOO_LARGE, "ErrorMessageSizeExceeded", "The request exceeds the maximum message size."));
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Map::new());
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(o)) => Ok(o),
        _ => Err(error(StatusCode::BAD_REQUEST, "BadRequest", "Send a JSON object.")),
    }
}

fn bad(code: &str, message: &str) -> Response {
    error(StatusCode::BAD_REQUEST, code, message)
}

fn too_large() -> Response {
    error(StatusCode::PAYLOAD_TOO_LARGE, "ErrorMessageSizeExceeded", "The message exceeds the maximum size allowed.")
}

// ---------------------------------------------------------------------------------------------- the draft

#[derive(Clone, Debug, PartialEq)]
struct Att {
    name: String,
    /// `type/subtype`, lower case.
    content_type: String,
    content_id: Option<String>,
    inline: bool,
    data: Vec<u8>,
}

/// A message being written: what its MIME is built from.
#[derive(Default)]
struct Draft {
    from: Option<Addr>,
    to: Vec<Addr>,
    cc: Vec<Addr>,
    bcc: Vec<Addr>,
    subject: String,
    html: Option<String>,
    text: Option<String>,
    importance: Option<&'static str>,
    /// `Sensitivity` header value: `personal`, `private` or `company-confidential` (none: normal).
    sensitivity: Option<&'static str>,
    /// `Return-Receipt-To` (`IsDeliveryReceiptRequested`).
    delivery_receipt: bool,
    /// `Disposition-Notification-To` (`IsReadReceiptRequested`).
    read_receipt: bool,
    message_id: Option<String>,
    in_reply_to: Option<String>,
    references: Option<String>,
    date: Option<i64>,
    attachments: Vec<Att>,
}

/// The `Sensitivity` header as Exchange reads it (`InboundMimeHeadersParser.ToSensitivity`); `Normal` and anything
/// unknown mean none.
fn sensitivity_of(raw: &[u8]) -> Option<&'static str> {
    match messages::header_value(raw, "Sensitivity").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("personal") => Some("personal"),
        Some("private") => Some("private"),
        Some("company-confidential") => Some("company-confidential"),
        _ => None,
    }
}

/// Graph's `sensitivity` names.
fn sensitivity_name(h: Option<&str>) -> &'static str {
    match h {
        Some("personal") => "personal",
        Some("private") => "private",
        Some("company-confidential") => "confidential",
        _ => "normal",
    }
}

/// What a message says about sensitivity and receipts, for every message JSON (`sensitivity`,
/// `isDeliveryReceiptRequested`, `isReadReceiptRequested`).
pub(crate) fn send_option_fields(v: &mut Value, msg: &Message<'_>) {
    let raw = msg.raw();
    v["sensitivity"] = json!(sensitivity_name(sensitivity_of(raw)));
    v["isDeliveryReceiptRequested"] = json!(messages::header_value(raw, "Return-Receipt-To").is_some_and(|h| !h.trim().is_empty()));
    v["isReadReceiptRequested"] = json!(messages::header_value(raw, "Disposition-Notification-To").is_some_and(|h| !h.trim().is_empty()));
}

/// The attachments of a stored message with their ids (`messages::attachment_parts`): the listed ones and the
/// images of the body.
fn parts_of(msg: &Message<'_>) -> Vec<(String, Att)> {
    messages::attachment_parts(msg)
        .into_iter()
        .map(|a| {
            let p = &a.part;
            let content_id = p.content_id().map(|c| c.trim().trim_matches(['<', '>']).to_owned()).filter(|c| !c.is_empty());
            let att = Att {
                name: p.attachment_name().map(str::trim).unwrap_or_default().to_owned(),
                content_type: content_type_of(p),
                inline: p.is_inline() && content_id.is_some(),
                content_id,
                data: messages::attachment_data(p),
            };
            (a.id, att)
        })
        .collect()
}

fn importance_of(msg: &Message<'_>) -> Option<&'static str> {
    match messages::header_value(msg.raw(), "Importance").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("high") => Some("high"),
        Some("low") => Some("low"),
        Some("normal") => Some("normal"),
        _ => None,
    }
}

/// A stored draft, back into the parts it was built from.
fn parse_draft(msg: &Message<'_>) -> Draft {
    let html = msg.root().html_body().any(|p| matches!(p.kind(), PartKind::Html)).then(|| msg.body_html(0).map(|c| c.into_owned())).flatten();
    let text = if html.is_some() { None } else { Some(msg.body_text(0).map(|c| c.into_owned()).unwrap_or_default()) };
    let header = |n: &str| messages::header_value(msg.raw(), n).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    Draft {
        from: people(msg.from()).into_iter().next(),
        to: people(msg.to()),
        cc: people(msg.cc()),
        bcc: people(msg.bcc()),
        subject: msg.subject().unwrap_or_default().to_owned(),
        html,
        text,
        importance: importance_of(msg),
        sensitivity: sensitivity_of(msg.raw()),
        delivery_receipt: header("Return-Receipt-To").is_some(),
        read_receipt: header("Disposition-Notification-To").is_some(),
        message_id: msg.message_id().map(str::to_owned),
        in_reply_to: header("In-Reply-To"),
        references: header("References"),
        date: msg.date().map(|d| d.to_timestamp()),
        attachments: parts_of(msg).into_iter().map(|(_, a)| a).collect(),
    }
}

fn mb_addr(list: &[Addr]) -> mail_builder::headers::address::Address<'static> {
    use mail_builder::headers::address::Address;
    Address::new_list(
        list.iter()
            .map(|p| if p.name.is_empty() { Address::new_address(None::<String>, p.address.clone()) } else { Address::new_address(Some(p.name.clone()), p.address.clone()) })
            .collect(),
    )
}

/// The MIME of a draft (with its `Bcc`, as a message the sender keeps). An HTML body gets a plain-text alternative.
fn build(d: &Draft) -> Vec<u8> {
    use mail_builder::{MessageBuilder, headers::text::Text, mime::MimePart};
    let mut b = MessageBuilder::new();
    if let Some(f) = &d.from {
        b = b.from(mb_addr(std::slice::from_ref(f)));
    }
    if !d.to.is_empty() {
        b = b.to(mb_addr(&d.to));
    }
    if !d.cc.is_empty() {
        b = b.cc(mb_addr(&d.cc));
    }
    if !d.bcc.is_empty() {
        b = b.bcc(mb_addr(&d.bcc));
    }
    b = b.subject(d.subject.clone());
    if let Some(m) = &d.message_id {
        b = b.message_id(m.trim_matches(['<', '>']).to_owned());
    }
    if let Some(m) = &d.in_reply_to {
        b = b.in_reply_to(m.trim_matches(['<', '>']).to_owned());
    }
    if let Some(m) = &d.references {
        let ids: Vec<String> = m.split_whitespace().map(|s| s.trim_matches(['<', '>']).to_owned()).filter(|s| !s.is_empty()).collect();
        if !ids.is_empty() {
            b = b.references(ids);
        }
    }
    if let Some(t) = d.date {
        b = b.date(t);
    }
    if let Some(i) = d.importance {
        b = b.header("Importance", Text::new(i));
    }
    if let Some(s) = d.sensitivity {
        b = b.header("Sensitivity", Text::new(s));
    }
    // Both go to the read receipt participant, else the sender,
    // else the From (a client's message: the From).
    if let Some(f) = d.from.as_ref().filter(|_| d.read_receipt || d.delivery_receipt) {
        if d.read_receipt {
            b = b.header("Disposition-Notification-To", mb_addr(std::slice::from_ref(f)));
        }
        if d.delivery_receipt {
            b = b.header("Return-Receipt-To", mb_addr(&[Addr { name: String::new(), address: f.address.clone() }]));
        }
    }
    b = match (&d.html, &d.text) {
        (Some(h), _) => b.text_body(html_to_text(h)).html_body(h.clone()),
        (None, Some(t)) => b.text_body(t.clone()),
        (None, None) => b.text_body(String::new()),
    };
    for a in &d.attachments {
        let ct = if a.content_type.is_empty() { "application/octet-stream".to_owned() } else { a.content_type.clone() };
        match (&a.content_id, a.inline) {
            (Some(cid), true) => {
                let mut part = MimePart::new(ct, a.data.clone()).inline().cid(cid.clone());
                if !a.name.is_empty() {
                    part = part.header("Content-Disposition", mail_builder::headers::content_type::ContentType::new("inline").attribute("filename", a.name.clone()));
                }
                b.attachments.get_or_insert_with(Vec::new).push(part);
            }
            _ => {
                let name = if a.name.is_empty() { "attachment".to_owned() } else { a.name.clone() };
                let mut part = MimePart::new(ct, a.data.clone()).attachment(name);
                if let Some(cid) = &a.content_id {
                    part = part.cid(cid.clone());
                }
                b.attachments.get_or_insert_with(Vec::new).push(part);
            }
        }
    }
    b.write_to_vec().unwrap_or_default()
}

/// Plain text of an HTML body for the `text/plain` alternative: tags dropped, block ends as line breaks, the common
/// entities decoded.
fn html_to_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len() / 2);
    let mut i = 0;
    while i < html.len() {
        let rest = &html[i..];
        if rest.starts_with('<') {
            let end = rest.find('>').map_or(html.len(), |e| i + e + 1);
            let tag = lower[i + 1..end.saturating_sub(1).max(i + 1)].trim_start_matches('/').split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("").to_owned();
            // Skip the content of elements that are not text.
            if matches!(tag.as_str(), "head" | "style" | "script" | "title") && !lower[i + 1..].starts_with('/') {
                let close = format!("</{tag}");
                i = lower[end.min(html.len())..].find(&close).map_or(html.len(), |p| end + p);
                continue;
            }
            // A line break always breaks; the edge of a block only ends a line that has text.
            if tag == "br" || (matches!(tag.as_str(), "p" | "div" | "tr" | "li" | "hr" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" | "table") && !out.is_empty() && !out.ends_with('\n')) {
                out.push('\n');
            }
            i = end;
            continue;
        }
        // `;` is ASCII: its byte position is a character boundary.
        if rest.starts_with('&')
            && let Some(semi) = rest.as_bytes()[..rest.len().min(12)].iter().position(|b| *b == b';')
        {
            let ent = &rest[1..semi];
            let ch = match ent {
                "nbsp" => Some(' '),
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => ent
                    .strip_prefix('#')
                    .and_then(|n| match n.strip_prefix(['x', 'X']) {
                        Some(h) => u32::from_str_radix(h, 16).ok(),
                        None => n.parse().ok(),
                    })
                    .and_then(char::from_u32),
            };
            if let Some(c) = ch {
                out.push(c);
                i += semi + 1;
                continue;
            }
        }
        let c = rest.chars().next().unwrap_or(' ');
        // Source line breaks are white space in HTML.
        out.push(if c == '\r' || c == '\n' { ' ' } else { c });
        i += c.len_utf8();
    }
    // At most one empty line in a row, no trailing blanks.
    let mut text = String::with_capacity(out.len());
    let mut empty = 0;
    for line in out.split('\n').map(str::trim_end) {
        if line.trim().is_empty() {
            empty += 1;
            if empty > 1 || text.is_empty() {
                continue;
            }
        } else {
            empty = 0;
        }
        text.push_str(line.trim_start_matches(' '));
        text.push_str("\r\n");
    }
    text.trim_end().to_owned()
}

fn html_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\n' => o.push_str("<br>"),
            '\r' => {}
            c => o.push(c),
        }
    }
    o
}

/// `data:` URIs of the draft's own images (as `GET` hands them to the editor) back into `cid:` references.
fn uninline_images(html: &str, atts: &[Att]) -> String {
    let mut out = html.to_owned();
    for a in atts.iter().filter(|a| a.inline && a.content_type.starts_with("image/")) {
        let Some(cid) = &a.content_id else { continue };
        let uri = messages::data_uri(&a.content_type, &a.data);
        if out.contains(&uri) {
            out = out.replace(&uri, &format!("cid:{cid}"));
        }
    }
    out
}

fn new_message_id(state: &AppState) -> String {
    format!("{}@{}", uuid::Uuid::new_v4().simple(), state.config.hostname)
}

fn me(account: &Account) -> Addr {
    Addr { name: account.display_name.clone(), address: account.primary_address.clone() }
}

// ---------------------------------------------------------------------------------------------- input

/// A syntactically valid address: `local@domain`, no white space, controls or characters that would change the
/// header it goes into.
fn valid_address(a: &str) -> bool {
    let Some((local, domain)) = a.rsplit_once('@') else { return false };
    a.len() <= MAX_ADDRESS_LEN
        && !local.is_empty()
        && local.len() <= 64
        && !domain.is_empty()
        && domain.len() <= 255
        && !a.chars().any(|c| c.is_control() || c.is_whitespace() || "<>(),;:\"[]\\".contains(c))
        && domain.split('.').all(|l| !l.is_empty() && l.chars().all(|c| c.is_alphanumeric() || c == '-'))
}

/// Text that goes into a header: no control characters (no CR/LF injection), bounded.
fn header_text(s: &str, max_chars: usize) -> Option<String> {
    let t = s.trim();
    (t.chars().count() <= max_chars && !t.chars().any(char::is_control)).then(|| t.to_owned())
}

/// A Graph recipient list: `[{"emailAddress": {"address": .., "name": ..}}]`.
fn recipients(v: &Value, field: &str) -> Result<Vec<Addr>, Response> {
    let invalid = |why: &str| bad("ErrorInvalidRecipients", &format!("{field}: {why}"));
    let Value::Array(list) = v else { return Err(invalid("must be a list")) };
    let mut out = Vec::with_capacity(list.len().min(64));
    for r in list {
        let e = r.get("emailAddress").unwrap_or(r);
        let address = e.get("address").and_then(Value::as_str).map(str::trim).unwrap_or_default();
        if !valid_address(address) {
            return Err(invalid("an address is not valid"));
        }
        let name = match e.get("name") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(n)) => header_text(n, MAX_NAME_CHARS).ok_or_else(|| invalid("a name is not valid"))?,
            Some(_) => return Err(invalid("a name is not valid")),
        };
        out.push(Addr { name, address: address.to_owned() });
    }
    Ok(out)
}

/// The fields of a message a client may set (`POST /me/messages`, `PATCH` of a draft, `message` of `sendMail` and of
/// the answers). `None`: not given.
#[derive(Default)]
struct Fields {
    subject: Option<String>,
    /// (is HTML, content)
    body: Option<(bool, String)>,
    to: Option<Vec<Addr>>,
    cc: Option<Vec<Addr>>,
    bcc: Option<Vec<Addr>>,
    importance: Option<&'static str>,
    /// `Some(None)`: normal.
    sensitivity: Option<Option<&'static str>>,
    delivery_receipt: Option<bool>,
    read_receipt: Option<bool>,
    /// `deferredSendTime`: `Some(None)` clears it.
    deferred: Option<Option<chrono::DateTime<chrono::Utc>>>,
    /// `from`: the sender chosen in the form's From field. The transport decides at submission whether the user may
    /// send as it.
    from: Option<Addr>,
    attachments: Vec<Att>,
}

const COMPOSE_FIELDS: [&str; 11] = [
    "from",
    "subject",
    "body",
    "toRecipients",
    "ccRecipients",
    "bccRecipients",
    "importance",
    "sensitivity",
    "isDeliveryReceiptRequested",
    "isReadReceiptRequested",
    "deferredSendTime",
];

fn fields(o: &Map<String, Value>, limits: &Limits, allow_attachments: bool) -> Result<Fields, Response> {
    let mut f = Fields::default();
    if let Some(s) = o.get("subject") {
        let s = match s {
            Value::String(s) => s.as_str(),
            Value::Null => "",
            _ => return Err(bad("ErrorInvalidPropertyValue", "subject must be a string.")),
        };
        f.subject = Some(header_text(s, MAX_SUBJECT_CHARS).ok_or_else(|| bad("ErrorInvalidPropertyValue", "subject is too long or not valid."))?);
    }
    if let Some(b) = o.get("body") {
        let html = match b.get("contentType").and_then(Value::as_str).map(str::to_ascii_lowercase).as_deref() {
            Some("html") => true,
            Some("text") | None => false,
            Some(_) => return Err(bad("ErrorInvalidPropertyValue", "body.contentType must be html or text.")),
        };
        let content = match b.get("content") {
            Some(Value::String(c)) => c.clone(),
            None | Some(Value::Null) => String::new(),
            Some(_) => return Err(bad("ErrorInvalidPropertyValue", "body.content must be a string.")),
        };
        if content.len() > limits.message {
            return Err(too_large());
        }
        f.body = Some((html, content));
    }
    for (key, slot) in [("toRecipients", &mut f.to), ("ccRecipients", &mut f.cc), ("bccRecipients", &mut f.bcc)] {
        if let Some(v) = o.get(key) {
            *slot = Some(recipients(v, key)?);
        }
    }
    if let Some(i) = o.get("importance") {
        f.importance = Some(match i.as_str().map(str::to_ascii_lowercase).as_deref() {
            Some("low") => "low",
            Some("normal") => "normal",
            Some("high") => "high",
            _ => return Err(bad("ErrorInvalidPropertyValue", "importance must be low, normal or high.")),
        });
    }
    if let Some(v) = o.get("sensitivity") {
        f.sensitivity = Some(match v.as_str().map(str::to_ascii_lowercase).as_deref() {
            Some("normal") => None,
            Some("personal") => Some("personal"),
            Some("private") => Some("private"),
            Some("confidential") => Some("company-confidential"),
            _ => return Err(bad("ErrorInvalidPropertyValue", "sensitivity must be normal, personal, private or confidential.")),
        });
    }
    for (key, slot) in [("isDeliveryReceiptRequested", &mut f.delivery_receipt), ("isReadReceiptRequested", &mut f.read_receipt)] {
        match o.get(key) {
            None => {}
            Some(Value::Bool(b)) => *slot = Some(*b),
            Some(_) => return Err(bad("ErrorInvalidPropertyValue", &format!("{key} must be true or false."))),
        }
    }
    match o.get("from") {
        None | Some(Value::Null) => {}
        Some(v) => {
            let mut list = recipients(&Value::Array(vec![v.clone()]), "from")?;
            f.from = list.pop();
        }
    }
    match o.get("deferredSendTime") {
        None => {}
        Some(Value::Null) => f.deferred = Some(None),
        Some(Value::String(t)) => {
            let t = chrono::DateTime::parse_from_rfc3339(t).map_err(|_| bad("ErrorInvalidPropertyValue", "deferredSendTime must be a date and time."))?.with_timezone(&chrono::Utc);
            if t > chrono::Utc::now() + chrono::Duration::days(366) {
                return Err(bad("ErrorInvalidPropertyValue", "deferredSendTime is too far ahead."));
            }
            f.deferred = Some(Some(t));
        }
        Some(_) => return Err(bad("ErrorInvalidPropertyValue", "deferredSendTime must be a date and time.")),
    }
    match o.get("attachments") {
        None | Some(Value::Null) => {}
        Some(Value::Array(list)) if allow_attachments => {
            if list.len() > MAX_ATTACHMENTS {
                return Err(bad("ErrorInvalidPropertyValue", "Too many attachments."));
            }
            for a in list {
                let Value::Object(a) = a else { return Err(bad("ErrorInvalidPropertyValue", "An attachment must be an object.")) };
                f.attachments.push(file_attachment(a, limits)?);
            }
        }
        Some(_) => return Err(bad("ErrorInvalidPropertyValue", "attachments are added with POST .../attachments.")),
    }
    Ok(f)
}

/// A Graph `fileAttachment`: `name`, `contentType`, `contentBytes` (base64), `isInline`, `contentId`.
fn file_attachment(a: &Map<String, Value>, limits: &Limits) -> Result<Att, Response> {
    use base64::Engine as _;
    let invalid = |why: &str| bad("ErrorInvalidPropertyValue", why);
    if let Some(t) = a.get("@odata.type").and_then(Value::as_str)
        && !t.eq_ignore_ascii_case("#microsoft.graph.fileAttachment")
    {
        return Err(invalid("Only file attachments are supported."));
    }
    let name = header_text(a.get("name").and_then(Value::as_str).unwrap_or_default(), MAX_NAME_CHARS).ok_or_else(|| invalid("name is too long or not valid."))?;
    let name = if name.is_empty() { "attachment".to_owned() } else { name };
    let ct = a.get("contentType").and_then(Value::as_str).unwrap_or_default().trim().to_ascii_lowercase();
    let token = |s: &str| !s.is_empty() && s.len() <= 127 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&b));
    let content_type = match ct.split_once('/') {
        Some((t, s)) if token(t) && token(s) => ct.clone(),
        _ => "application/octet-stream".to_owned(),
    };
    let b64 = a.get("contentBytes").and_then(Value::as_str).ok_or_else(|| invalid("contentBytes is required."))?;
    // The decoded size is three quarters of the text: refuse before decoding what could not fit.
    if b64.len() / 4 * 3 > limits.message {
        return Err(too_large());
    }
    let data = base64::engine::general_purpose::STANDARD.decode(b64.trim()).map_err(|_| invalid("contentBytes is not valid base64."))?;
    let inline = a.get("isInline").and_then(Value::as_bool).unwrap_or(false);
    let content_id = match a.get("contentId") {
        None | Some(Value::Null) => None,
        Some(Value::String(c)) => {
            let c = c.trim().trim_matches(['<', '>']);
            if c.is_empty() || c.len() > 255 || !c.bytes().all(|b| b.is_ascii_graphic() && !b"<>\"\\()[],;:".contains(&b)) {
                return Err(invalid("contentId is not valid."));
            }
            Some(c.to_owned())
        }
        Some(_) => return Err(invalid("contentId is not valid.")),
    };
    if inline && content_id.is_none() {
        return Err(invalid("An inline attachment needs a contentId."));
    }
    Ok(Att { name, content_type, content_id, inline, data })
}

impl Fields {
    fn apply(self, d: &mut Draft) {
        if let Some(s) = self.subject {
            d.subject = s;
        }
        if let Some((html, content)) = self.body {
            if html {
                d.html = Some(uninline_images(&content, &d.attachments));
                d.text = None;
            } else {
                d.html = None;
                d.text = Some(content);
            }
        }
        if let Some(v) = self.to {
            d.to = v;
        }
        if let Some(v) = self.cc {
            d.cc = v;
        }
        if let Some(v) = self.bcc {
            d.bcc = v;
        }
        if let Some(i) = self.importance {
            d.importance = Some(i);
        }
        if let Some(s) = self.sensitivity {
            d.sensitivity = s;
        }
        if let Some(r) = self.delivery_receipt {
            d.delivery_receipt = r;
        }
        if let Some(r) = self.read_receipt {
            d.read_receipt = r;
        }
        if let Some(a) = self.from {
            d.from = Some(a);
        }
        d.attachments.extend(self.attachments);
    }
}

/// The From a stored draft keeps: the mailbox's own (with its display name) unless the form chose another address.
fn keep_from(account: &Account, d: &Draft) -> Addr {
    match &d.from {
        Some(f) if !f.address.eq_ignore_ascii_case(&account.primary_address) => f.clone(),
        _ => me(account),
    }
}

/// The checks every built draft passes: recipient count and size.
fn check(d: &Draft, raw: &[u8], limits: &Limits) -> Result<(), Response> {
    if d.to.len() + d.cc.len() + d.bcc.len() > limits.recipients {
        return Err(bad("ErrorTooManyRecipients", "The message has too many recipients."));
    }
    if d.attachments.len() > MAX_ATTACHMENTS {
        return Err(bad("ErrorInvalidPropertyValue", "Too many attachments."));
    }
    if raw.len() > limits.message {
        return Err(too_large());
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------- store

fn created(v: Value) -> Response {
    let mut r = ok_json(v);
    *r.status_mut() = StatusCode::CREATED;
    r
}

fn accepted() -> Response {
    StatusCode::ACCEPTED.into_response()
}

async fn drafts_folder(state: &AppState, account: &Account) -> Result<i64, Response> {
    state.store.folder_by_role(account.id, FolderRole::Drafts).await.map(|f| f.id).map_err(mutation_error)
}

/// Exchange's mark on a message a client wrote (see [`ORIGINATOR_DELIVERY_REPORT`]).
async fn mark_originated(state: &AppState, account: &Account, item_id: i64, d: &Draft) {
    let _ = state.store.set_item_overlay(account.id, item_id, &receipt_props(d), &[]).await;
}

/// The receipt requests of a message as MAPI properties: `PidTagOriginatorDeliveryReportRequested` (what Exchange
/// creates with every message a client writes, true when a delivery receipt is requested) and
/// `PidTagReadReceiptRequested` (`MessageItem.IsReadReceiptRequested`).
fn receipt_props(d: &Draft) -> Vec<ex_store::PropBlob> {
    vec![
        ex_store::PropBlob { tag: ORIGINATOR_DELIVERY_REPORT, value: vec![u8::from(d.delivery_receipt)] },
        ex_store::PropBlob { tag: READ_RECEIPT_REQUESTED, value: vec![u8::from(d.read_receipt)] },
    ]
}

/// Stores a new draft in Drafts (draft and read, as EWS `CreateItem` `SaveOnly` stores one).
async fn save_new(state: &AppState, account: &Account, raw: &[u8], d: &Draft) -> Result<Item, Response> {
    let folder = drafts_folder(state, account).await?;
    // A new item needs the mailbox under its ProhibitSendReceive quota.
    state.store.check_receive_quota(account.id, 0).await.map_err(mutation_error)?;
    let item = state.store.append_message(account.id, folder, raw, Flags(0).with(Flags::DRAFT).with(Flags::SEEN), &[], None).await.map_err(mutation_error)?;
    mark_originated(state, account, item.id, d).await;
    Ok(item)
}

async fn full_of(state: &AppState, item: &Item) -> Result<Value, Response> {
    let raw = messages::mime_of(state, item).await?;
    let msg = raw.as_deref().and_then(|r| MessageParser::default().parse(r));
    let mut v = messages::full_json(item, msg.as_ref(), true);
    if item.flags.contains(Flags::DRAFT) {
        let overlay = state.store.item_overlay(item.account_id, item.id).await.unwrap_or_default();
        v["deferredSendTime"] = json!(ex_smtp::deferred::time_of(&overlay).map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string()));
    }
    Ok(v)
}

/// Sets or clears the deferred send time of a draft.
async fn set_deferred(state: &AppState, account: &Account, item_id: i64, t: Option<chrono::DateTime<chrono::Utc>>) -> Result<(), Response> {
    let r = match t {
        Some(t) => state.store.set_item_overlay(account.id, item_id, &[ex_smtp::deferred::blob(t)], &[]).await,
        None => state.store.set_item_overlay(account.id, item_id, &[], &[0x3FEF]).await,
    };
    r.map(|_| ()).map_err(mutation_error)
}

/// A draft of the account (a message with the draft flag in a folder the client lists), its MIME and the parsed
/// draft. Anything else is 404 (not the account's) or 400 (a message that was sent or received).
async fn load_draft(state: &AppState, account: &Account, id: &str) -> Result<(Item, Draft), Response> {
    let tree = api::tree(state, account).await?;
    let item = find(state, account, &tree, id).await?;
    if !item.flags.contains(Flags::DRAFT) {
        return Err(bad("ErrorInvalidOperation", "Only a draft can be changed or sent."));
    }
    let raw = messages::mime_of(state, &item).await?.ok_or_else(not_found)?;
    let msg = MessageParser::default().parse(&raw[..]).ok_or_else(|| bad("ErrorInvalidOperation", "The draft cannot be read."))?;
    Ok((item, parse_draft(&msg)))
}

// ---------------------------------------------------------------------------------------------- handlers

/// `POST /me/messages`: a new draft in Drafts; 201 with the message.
pub async fn create(state: &AppState, actor: &Account, account: &Account, body: Body) -> Response {
    let limits = limits(state, actor).await;
    let o = tri!(read_json(body, limits.request()).await);
    let f = tri!(fields(&o, &limits, true));
    let deferred = f.deferred;
    let mut d = Draft { from: Some(me(account)), message_id: Some(new_message_id(state)), date: Some(chrono::Utc::now().timestamp()), html: None, text: Some(String::new()), ..Default::default() };
    f.apply(&mut d);
    d.from = Some(keep_from(account, &d));
    let raw = build(&d);
    tri!(check(&d, &raw, &limits));
    let item = tri!(save_new(state, account, &raw, &d).await);
    if let Some(Some(t)) = deferred {
        tri!(set_deferred(state, account, item.id, Some(t)).await);
    }
    created(tri!(full_of(state, &item).await))
}

/// `PATCH /me/messages/{id}`: `isRead` / `flag` of any message; `subject`, `body`, the recipients and `importance`
/// of a draft only (Graph: a sent or received message keeps them).
pub async fn patch(state: &AppState, actor: &Account, account: &Account, id: &str, body: Body) -> Response {
    let limits = limits(state, actor).await;
    let o = tri!(read_json(body, limits.request()).await);
    if !COMPOSE_FIELDS.iter().any(|k| o.contains_key(*k)) {
        if o.contains_key("attachments") {
            return bad("ErrorInvalidPropertyValue", "attachments are added with POST .../attachments.");
        }
        return messages::patch_flags(state, account, id, &o).await;
    }
    let flags = tri!(messages::flag_fields(&o));
    let f = tri!(fields(&o, &limits, false));
    let (item, mut d) = tri!(load_draft(state, account, id).await);
    let deferred = f.deferred;
    let receipts_changed = f.delivery_receipt.is_some() || f.read_receipt.is_some();
    f.apply(&mut d);
    d.from = Some(keep_from(account, &d));
    let raw = build(&d);
    tri!(check(&d, &raw, &limits));
    let mut item = match state.store.replace_message_content(account.id, item.id, &raw).await {
        Ok(i) => i,
        Err(e) => return mutation_error(e),
    };
    if receipts_changed {
        mark_originated(state, account, item.id, &d).await;
    }
    if let Some(t) = deferred {
        tri!(set_deferred(state, account, item.id, t).await);
        // A scheduled message that is changed to unscheduled is a draft again; one scheduled again waits in the Outbox.
        item = tri!(state.store.item(account.id, item.id).await.map_err(mutation_error));
    }
    let item = tri!(messages::apply_flags(state, account, item, flags).await);
    ok_json(tri!(full_of(state, &item).await))
}

/// `POST /me/messages/{id}/attachments`: a file attachment added to a draft; 201 with the attachment.
pub async fn add_attachment(state: &AppState, actor: &Account, account: &Account, id: &str, body: Body) -> Response {
    let limits = limits(state, actor).await;
    let o = tri!(read_json(body, limits.request()).await);
    let att = tri!(file_attachment(&o, &limits));
    let (item, mut d) = tri!(load_draft(state, account, id).await);
    if d.attachments.len() >= MAX_ATTACHMENTS {
        return bad("ErrorInvalidPropertyValue", "Too many attachments.");
    }
    d.attachments.push(att.clone());
    let raw = build(&d);
    tri!(check(&d, &raw, &limits));
    if let Err(e) = state.store.replace_message_content(account.id, item.id, &raw).await {
        return mutation_error(e);
    }
    // The new attachment's id in the rebuilt message: the last part equal to it.
    let Some(msg) = MessageParser::default().parse(&raw[..]) else { return not_found() };
    let found = parts_of(&msg).into_iter().rev().find(|(_, a)| a.name == att.name && a.data == att.data && a.content_id == att.content_id);
    let Some((aid, a)) = found else {
        tracing::error!("web mail: an added attachment is missing from the rebuilt draft");
        return error(StatusCode::INTERNAL_SERVER_ERROR, "InternalServerError", "Internal error.");
    };
    created(attachment_json(&aid, &a))
}

fn attachment_json(id: &str, a: &Att) -> Value {
    json!({
        "@odata.type": "#microsoft.graph.fileAttachment",
        "id": id,
        "name": a.name,
        "contentType": a.content_type,
        "size": a.data.len(),
        "isInline": a.inline,
        "contentId": a.content_id,
    })
}

/// `DELETE /me/messages/{id}/attachments/{aid}`: removes an attachment (listed or an image of the body) of a draft.
pub async fn delete_attachment(state: &AppState, account: &Account, id: &str, aid: &str) -> Response {
    let tree = tri!(api::tree(state, account).await);
    let item = tri!(find(state, account, &tree, id).await);
    if !item.flags.contains(Flags::DRAFT) {
        return bad("ErrorInvalidOperation", "Only a draft can be changed.");
    }
    let raw = match messages::mime_of(state, &item).await {
        Ok(Some(r)) => r,
        Ok(None) => return not_found(),
        Err(r) => return r,
    };
    let Some(msg) = MessageParser::default().parse(&raw[..]) else { return not_found() };
    let parts = parts_of(&msg);
    let Some(pos) = parts.iter().position(|(id, _)| id == aid) else { return not_found() };
    let mut d = parse_draft(&msg);
    d.attachments.remove(pos);
    let raw = build(&d);
    match state.store.replace_message_content(account.id, item.id, &raw).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => mutation_error(e),
    }
}

// ---------------------------------------------------------------------------------------------- answers

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Reply,
    ReplyAll,
    Forward,
}

impl Kind {
    fn verb(self) -> i32 {
        match self {
            Kind::Reply => ex_store::last_verb::VERB_REPLY,
            Kind::ReplyAll => ex_store::last_verb::VERB_REPLY_ALL,
            Kind::Forward => ex_store::last_verb::VERB_FORWARD,
        }
    }
}

/// The subject of the answer: `RE: ` / `FW: ` in front unless it already starts with one (Exchange's
/// `ReplyForwardCommon` with the default `SubjectPrefix`; also the EWS answer, `ex_ews` `respond::prefixed`).
fn prefixed(subject: &str, kind: Kind) -> String {
    let (known, prefix): (&[&str], &str) = if kind == Kind::Forward { (&["fw:", "fwd:"], "FW: ") } else { (&["re:"], "RE: ") };
    let lower = subject.trim_start().to_ascii_lowercase();
    if known.iter().any(|p| lower.starts_with(p)) { subject.to_owned() } else { format!("{prefix}{subject}") }
}

fn list(p: &[Addr]) -> String {
    p.iter().map(|p| if p.name.is_empty() { p.address.clone() } else { format!("{} <{}>", p.name, p.address) }).collect::<Vec<_>>().join("; ")
}

/// The header block Outlook puts between the new text and the quoted original: From, Sent, To, Cc (when any),
/// Subject. `Sent` in the form Outlook writes it (`Monday, January 15, 2027 8:04 AM`), in the user's time zone (the
/// request's `Prefer: outlook.timezone`; UTC without one), as Outlook writes it in the zone of the writer.
fn quote_header(o: &Message<'_>, zone: &ex_cal::Zone) -> Vec<(&'static str, String)> {
    let from: Vec<Addr> = people(o.from()).into_iter().take(1).collect();
    let mut h = vec![("From", list(&from))];
    if let Some(d) = o.date().and_then(|d| chrono::DateTime::from_timestamp(d.to_timestamp(), 0)) {
        h.push(("Sent", zone.to_local(d).format("%A, %B %-d, %Y %-I:%M %p").to_string()));
    }
    h.push(("To", list(&people(o.to()))));
    let cc = people(o.cc());
    if !cc.is_empty() {
        h.push(("Cc", list(&cc)));
    }
    h.push(("Subject", o.subject().unwrap_or_default().to_owned()));
    h
}

/// What sits inside `<body>` of an HTML document (the whole text when it has no `<body>`).
fn body_inner(html: &str) -> &str {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<body").and_then(|b| lower[b..].find('>').map(|e| b + e + 1)).unwrap_or(0);
    let end = lower.rfind("</body").filter(|e| *e >= start).unwrap_or(html.len());
    &html[start..end]
}

/// The HTML body of an answer: the comment, Outlook's separator and header block (`divRplyFwdMsg`), then the
/// original's body.
fn answer_html(comment: &str, o: &Message<'_>, zone: &ex_cal::Zone) -> String {
    let head: Vec<String> = quote_header(o, zone).iter().map(|(k, v)| format!("<b>{k}:</b> {}", html_escape(v))).collect();
    let original = if o.root().html_body().any(|p| matches!(p.kind(), PartKind::Html)) {
        body_inner(&o.body_html(0).unwrap_or_default()).to_owned()
    } else {
        format!("<div>{}</div>", html_escape(&o.body_text(0).unwrap_or_default()))
    };
    format!(
        "<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\"></head><body>\
         <div>{}</div>\
         <div id=\"appendonsend\"></div>\
         <hr style=\"display:inline-block;width:98%\" tabindex=\"-1\">\
         <div id=\"divRplyFwdMsg\" dir=\"ltr\"><font face=\"Calibri, sans-serif\" style=\"font-size:11pt\" color=\"#000000\">{}</font>\
         <div>&nbsp;</div></div>{original}</body></html>",
        if comment.is_empty() { "<br>".to_owned() } else { html_escape(comment) },
        head.join("<br>"),
    )
}

fn push_unique(into: &mut Vec<Addr>, p: &Addr, skip: &str) {
    if !p.address.is_empty() && !p.address.eq_ignore_ascii_case(skip) && !into.iter().any(|q| q.address.eq_ignore_ascii_case(&p.address)) {
        into.push(p.clone());
    }
}

/// `POST /me/messages/{id}/createReply`, `/createReplyAll`, `/createForward`: a draft answering the message, in
/// Drafts; 201 with the draft. Optional body: `comment` (text above the quoted original) and `message` (fields of
/// the draft that replace the computed ones).
///
/// Recipients follow Exchange's `ReplyForwardCommon` as the EWS answer does: a reply goes to `Reply-To` or else the
/// sender; reply all adds everyone in To and Cc but the user; replying to one's own message answers its recipients.
/// `In-Reply-To` (not on a forward) and `References` link the answer into the thread. A forward carries the
/// original's attachments; a reply carries the images of the quoted body.
///
/// The quoted `Sent:` line is in the zone of `Prefer: outlook.timezone="<IANA or Windows name>"` (UTC without one).
pub async fn create_answer(state: &AppState, actor: &Account, account: &Account, id: &str, which: &str, headers: &axum::http::HeaderMap, body: Body) -> Response {
    let zone = crate::event::prefer_zone(headers).zone;
    let kind = match which {
        "createReply" => Kind::Reply,
        "createReplyAll" => Kind::ReplyAll,
        _ => Kind::Forward,
    };
    let limits = limits(state, actor).await;
    let o = tri!(read_json(body, limits.request()).await);
    let comment = match o.get("comment") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(c)) if c.chars().count() <= MAX_COMMENT_CHARS => c.clone(),
        Some(_) => return bad("ErrorInvalidPropertyValue", "comment must be a string of at most 1048576 characters."),
    };
    let overrides = match o.get("message") {
        None | Some(Value::Null) => Fields::default(),
        Some(Value::Object(m)) => tri!(fields(m, &limits, false)),
        Some(_) => return bad("ErrorInvalidPropertyValue", "message must be an object."),
    };
    let tree = tri!(api::tree(state, account).await);
    let orig = tri!(find(state, account, &tree, id).await);
    let raw = match messages::mime_of(state, &orig).await {
        Ok(Some(r)) => r,
        Ok(None) => return bad("ErrorInvalidReferenceItem", "The message cannot be answered."),
        Err(r) => return r,
    };
    let Some(om) = MessageParser::default().parse(&raw[..]) else { return bad("ErrorInvalidReferenceItem", "The message cannot be answered.") };
    let mine = account.primary_address.clone();
    let mut d = Draft {
        from: Some(me(account)),
        subject: prefixed(om.subject().unwrap_or_default(), kind),
        message_id: Some(new_message_id(state)),
        date: Some(chrono::Utc::now().timestamp()),
        ..Default::default()
    };
    let (from, to, cc, reply_to) = (people(om.from()), people(om.to()), people(om.cc()), people(om.reply_to()));
    if kind != Kind::Forward {
        d.to = if reply_to.is_empty() { from.into_iter().take(1).collect() } else { reply_to };
        if kind == Kind::ReplyAll {
            let first = d.to.clone();
            for p in to.iter().chain(&cc) {
                if !first.iter().any(|f| f.address.eq_ignore_ascii_case(&p.address)) {
                    push_unique(&mut d.cc, p, &mine);
                }
            }
            // Replying to one's own message answers the people it went to.
            if d.to.iter().all(|p| p.address.eq_ignore_ascii_case(&mine)) {
                d.to = to.clone();
                d.cc.retain(|p| !to.iter().any(|t| t.address.eq_ignore_ascii_case(&p.address)));
            }
            d.to.retain(|p| !p.address.eq_ignore_ascii_case(&mine) || to.is_empty());
        }
    }
    if let Some(id) = om.message_id() {
        let id = format!("<{}>", id.trim_matches(['<', '>']));
        if kind != Kind::Forward {
            d.in_reply_to = Some(id.clone());
        }
        let refs = messages::header_value(om.raw(), "References").map(|r| r.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|r| !r.is_empty());
        d.references = Some(match refs {
            Some(r) if !r.contains(&id) => format!("{r} {id}"),
            Some(r) => r,
            None => id,
        });
    }
    d.html = Some(answer_html(&comment, &om, &zone));
    let atts = parts_of(&om).into_iter().map(|(_, a)| a);
    d.attachments = if kind == Kind::Forward { atts.collect() } else { atts.filter(|a| a.inline).collect() };
    overrides.apply(&mut d);
    let raw = build(&d);
    // An answer may be saved over the size limit (the original was that large); sending it is refused.
    if d.to.len() + d.cc.len() + d.bcc.len() > limits.recipients {
        return bad("ErrorTooManyRecipients", "The message has too many recipients.");
    }
    let item = tri!(save_new(state, account, &raw, &d).await);
    let mut props = item.props.clone();
    if !props.is_object() {
        props = json!({});
    }
    props[ANSWERS_KEY] = json!({ "id": orig.id, "verb": kind.verb() });
    let item = match state.store.update_props(account.id, item.id, &item.subject, &props).await {
        Ok(i) => i,
        Err(e) => return mutation_error(e),
    };
    created(tri!(full_of(state, &item).await))
}

// ---------------------------------------------------------------------------------------------- sending

/// Hands a built message to the submission path and files the copy it returns in the mailbox's Sent Items (`save`).
/// `actor`, the signed-in user, is the submitter: the transport checks their right to send from the mailbox
/// and names them as the Sender of a message sent on behalf.
async fn submit(state: &AppState, actor: &Account, account: &Account, raw: &[u8], save: bool) -> Result<(), Response> {
    state.store.check_send_quota(account.id).await.map_err(mutation_error)?;
    let sent = ex_smtp::submit(state, actor, raw, &[]).await.map_err(|e| {
        tracing::info!(user = %actor.primary_address, error = %e, "web mail send failed");
        match e {
            ex_smtp::SubmitError::SendAsDenied => error(StatusCode::FORBIDDEN, "ErrorSendAsDenied", "You can't send as this sender."),
            ex_smtp::SubmitError::NoRecipients => bad("ErrorInvalidRecipients", "A message can't be sent because it contains no recipients."),
            ex_smtp::SubmitError::InvalidRecipient(_) => bad("ErrorInvalidRecipients", "At least one recipient isn't valid."),
            ex_smtp::SubmitError::InvalidMessage(_) => bad("ErrorMimeContentInvalid", "The message is not valid."),
            ex_smtp::SubmitError::MessageTooLarge => too_large(),
            ex_smtp::SubmitError::Temporary(_) => error(StatusCode::SERVICE_UNAVAILABLE, "ServiceUnavailable", "The message could not be sent now; try again."),
        }
    })?;
    if save {
        let sent_items = state.store.folder_by_role(account.id, FolderRole::SentItems).await.map_err(mutation_error)?;
        state.store.check_receive_quota(account.id, 0).await.map_err(mutation_error)?;
        let copy = state.store.append_message(account.id, sent_items.id, &sent, Flags::SEEN, &[], None).await.map_err(mutation_error)?;
        let requested = |h: &str| messages::header_value(&sent, h).is_some_and(|v| !v.trim().is_empty());
        let marks = Draft { delivery_receipt: requested("Return-Receipt-To"), read_receipt: requested("Disposition-Notification-To"), ..Default::default() };
        mark_originated(state, account, copy.id, &marks).await;
    } else if let Err(e) = state.store.keep_sent_without_copy(account.id, &sent).await {
        tracing::warn!(error = %e, "web mail: a sent message of a held mailbox was not kept");
    }
    Ok(())
}

fn save_to_sent(o: &Map<String, Value>) -> Result<bool, Response> {
    match o.get("saveToSentItems") {
        None | Some(Value::Null) => Ok(true),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(bad("ErrorInvalidPropertyValue", "saveToSentItems must be true or false.")),
    }
}

/// `POST /me/messages/{id}/send`: sends a draft; 202. The draft is consumed: its sent copy goes to Sent Items, and
/// the message it answers is marked replied to / forwarded.
pub async fn send(state: &AppState, actor: &Account, account: &Account, id: &str, body: Body) -> Response {
    let limits = limits(state, actor).await;
    let o = tri!(read_json(body, 16 << 10).await);
    let save = tri!(save_to_sent(&o));
    let (item, mut d) = tri!(load_draft(state, account, id).await);
    // The time of sending, not of the draft's creation (Exchange stamps `ClientSubmitTime` at submission).
    d.date = Some(chrono::Utc::now().timestamp());
    d.from = Some(keep_from(account, &d));
    let raw = build(&d);
    tri!(check(&d, &raw, &limits));
    // A time already past is dropped
    // (`ConvertSendOptionProps`) and the message goes now.
    let overlay = state.store.item_overlay(account.id, item.id).await.unwrap_or_default();
    let later = ex_smtp::deferred::time_of(&overlay).filter(|t| *t > chrono::Utc::now());
    if let Some(t) = later {
        // It goes out later as the mailbox's own message: the right to send as it is decided now.
        tri!(crate::mailboxes::require_send_as(state, actor, account).await);
        tri!(state.store.check_send_quota(account.id).await.map_err(mutation_error));
        tri!(state.store.replace_message_content(account.id, item.id, &raw).await.map_err(mutation_error));
        // What goes out with it is decided when it goes out: Sent Items copy (`saveToSentItems`) and the answered mark.
        let answers = item.props.get(ANSWERS_KEY).and_then(|a| Some(ex_smtp::deferred::Answers { account: account.id, item: a.get("id")?.as_i64()?, verb: a.get("verb")?.as_i64()? as i32 }));
        let envelope = ex_smtp::deferred::Envelope { recipients: Vec::new(), save, folder: None, answers };
        tri!(ex_smtp::deferred::hold(state, account.id, item.id, t, &envelope).await.map_err(mutation_error));
        return accepted();
    }
    if overlay.iter().any(|b| b.tag == 0x3FEF_0040) {
        let _ = set_deferred(state, account, item.id, None).await;
    }
    tri!(submit(state, actor, account, &raw, save).await);
    mark_answered_by(state, account, &item).await;
    // `submit` kept what was sent (the copy, or in Purges under a hold): the draft is not a second one.
    if let Err(e) = state.store.destroy_item(account.id, item.id).await {
        tracing::warn!(error = %e, "web mail: a sent draft could not be removed");
    }
    accepted()
}

/// The message a draft answers is marked replied to / forwarded.
async fn mark_answered_by(state: &AppState, account: &Account, item: &Item) {
    if let Some(a) = item.props.get(ANSWERS_KEY)
        && let (Some(orig), Some(verb)) = (a.get("id").and_then(Value::as_i64), a.get("verb").and_then(Value::as_i64))
        && let Ok(o) = state.store.item(account.id, orig).await
        && !o.flags.contains(Flags::ASSOCIATED)
    {
        let _ = state.store.mark_answered(account.id, o.id, verb as i32, chrono::Utc::now()).await;
    }
}

/// `POST /me/sendMail` with `message` (the fields of a new message, attachments included) and `saveToSentItems`
/// (default true): sends without a draft; 202.
pub async fn send_mail(state: &AppState, actor: &Account, account: &Account, body: Body) -> Response {
    let limits = limits(state, actor).await;
    let o = tri!(read_json(body, limits.request()).await);
    let save = tri!(save_to_sent(&o));
    let Some(Value::Object(m)) = o.get("message") else { return bad("ErrorInvalidPropertyValue", "message is required.") };
    let f = tri!(fields(m, &limits, true));
    let mut d = Draft { from: Some(me(account)), message_id: Some(new_message_id(state)), date: Some(chrono::Utc::now().timestamp()), text: Some(String::new()), ..Default::default() };
    f.apply(&mut d);
    d.from = Some(keep_from(account, &d));
    let raw = build(&d);
    tri!(check(&d, &raw, &limits));
    tri!(submit(state, actor, account, &raw, save).await);
    accepted()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_header_text_are_checked() {
        for ok in ["a@b.c", "first.last+tag@example.co.uk", "x@localhost"] {
            assert!(valid_address(ok), "{ok}");
        }
        for bad in ["", "a", "@b.c", "a@", "a b@c.d", "a@b..c", "a@b.c\r\nBcc: x@y.z", "<a@b.c>", "a,b@c.d", &format!("{}@b.c", "x".repeat(65))] {
            assert!(!valid_address(bad), "{bad}");
        }
        assert_eq!(header_text("  Hi  ", 10).as_deref(), Some("Hi"));
        assert!(header_text("a\r\nBcc: x", 100).is_none());
        assert!(header_text(&"x".repeat(11), 10).is_none());
    }

    #[test]
    fn prefixes_like_outlook() {
        assert_eq!(prefixed("Hello", Kind::Reply), "RE: Hello");
        assert_eq!(prefixed("Re: Hello", Kind::ReplyAll), "Re: Hello");
        assert_eq!(prefixed("Hello", Kind::Forward), "FW: Hello");
        assert_eq!(prefixed("Fwd: Hello", Kind::Forward), "Fwd: Hello");
        assert_eq!(prefixed("RE: Hello", Kind::Forward), "FW: RE: Hello");
    }

    #[test]
    fn html_becomes_text() {
        assert_eq!(html_to_text("&é;x&#xZZ;"), "&é;x&#xZZ;");
        let t = html_to_text("<html><head><style>p{}</style><title>x</title></head><body><p>Hi&nbsp;<b>there</b></p><div>a &amp; b &#228;</div><br>end</body></html>");
        assert_eq!(t, "Hi there\r\na & b \u{e4}\r\n\r\nend");
    }

    #[test]
    fn body_inner_takes_the_body() {
        assert_eq!(body_inner("<html><BODY class=x>in</body></html>"), "in");
        assert_eq!(body_inner("<p>x</p>"), "<p>x</p>");
    }

    #[test]
    fn built_draft_parses_back() {
        let d = Draft {
            from: Some(Addr { name: "Alice".into(), address: "alice@example.com".into() }),
            to: vec![Addr { name: "Bob B".into(), address: "bob@example.com".into() }],
            bcc: vec![Addr { name: String::new(), address: "hidden@example.com".into() }],
            subject: "Grüße".into(),
            html: Some("<p>Hi <img src=\"cid:img1\"></p>".into()),
            importance: Some("high"),
            message_id: Some("abc@h".into()),
            in_reply_to: Some("<x@y>".into()),
            references: Some("<w@y> <x@y>".into()),
            attachments: vec![
                Att { name: "a.pdf".into(), content_type: "application/pdf".into(), content_id: None, inline: false, data: b"%PDF".to_vec() },
                Att { name: "i.png".into(), content_type: "image/png".into(), content_id: Some("img1".into()), inline: true, data: b"\x89PNG".to_vec() },
            ],
            ..Default::default()
        };
        let raw = build(&d);
        let msg = MessageParser::default().parse(&raw[..]).unwrap();
        let back = parse_draft(&msg);
        assert_eq!((back.subject.as_str(), back.importance, back.to[0].address.as_str(), back.bcc[0].address.as_str()), ("Grüße", Some("high"), "bob@example.com", "hidden@example.com"));
        assert_eq!(back.in_reply_to.as_deref(), Some("<x@y>"));
        assert!(back.html.as_deref().unwrap().contains("cid:img1"));
        let mut names: Vec<_> = back.attachments.iter().map(|a| (a.name.as_str(), a.inline, a.data.len())).collect();
        names.sort();
        assert_eq!(names, [("a.pdf", false, 4), ("i.png", true, 4)]);
        // The data: URI the editor gets is turned back into the reference.
        let png = &back.attachments.iter().find(|a| a.inline).unwrap().clone();
        let html = format!("<img src=\"{}\">", messages::data_uri(&png.content_type, &png.data));
        assert_eq!(uninline_images(&html, std::slice::from_ref(png)), "<img src=\"cid:img1\">");
    }
}
