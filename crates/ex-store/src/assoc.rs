//! Recipients and attachments of a folder-associated message (FAI).
//!
//! Exchange keeps them on an associated message like on any message (`MapiMessage` recipient and attachment tables). An
//! associated message here has no message file (its properties are the item row and its overlay), so the recipient and
//! attachment tables are kept as one small MIME document (To/Cc/Bcc headers and the attachments) in the item's `props`,
//! under [`ASSOCIATED_CONTENT_KEY`]. A copy or move of the item carries it along (the row is copied).

use crate::Item;
use base64::Engine;
use mail_parser::MessageParser;

/// Key of `Item::props` that holds the recipient and attachment document (base64 of an RFC 5322 message).
pub const ASSOCIATED_CONTENT_KEY: &str = "associatedContent";

/// Upper bound of a stored document; a client cannot make the item row unbounded.
const MAX_CONTENT: usize = 64 << 20;

/// One recipient of an associated message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssociatedRecipient {
    /// `1` To, `2` Cc, `3` Bcc (`PidTagRecipientType`).
    pub kind: u8,
    pub name: String,
    pub email: String,
}

/// One attachment of an associated message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssociatedAttachment {
    pub file_name: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// What an associated message carries besides its properties.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssociatedContent {
    pub recipients: Vec<AssociatedRecipient>,
    pub attachments: Vec<AssociatedAttachment>,
}

/// The stored recipient and attachment document of an item as raw RFC 5322, if it has one.
pub fn associated_content_raw(item: &Item) -> Option<Vec<u8>> {
    let text = item.props.get(ASSOCIATED_CONTENT_KEY)?.as_str()?;
    base64::engine::general_purpose::STANDARD.decode(text).ok().filter(|r| r.len() <= MAX_CONTENT)
}

/// The JSON value to store under [`ASSOCIATED_CONTENT_KEY`] for a document; `None` when it is too large.
pub fn associated_content_value(raw: &[u8]) -> Option<serde_json::Value> {
    (raw.len() <= MAX_CONTENT).then(|| serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(raw)))
}

/// The recipients and attachments of an associated message (empty for an item that has none).
// The recipient and attachment tables of the message (`MapiMessage`), here read for reply-rule templates
// (`RuleReplyCreation`: the template's To list and attachments).
pub fn associated_content(item: &Item) -> AssociatedContent {
    let Some(raw) = associated_content_raw(item) else { return AssociatedContent::default() };
    let Some(msg) = MessageParser::default().parse(&raw) else { return AssociatedContent::default() };
    let mut out = AssociatedContent::default();
    let lists = [(1u8, msg.to()), (2, msg.cc()), (3, msg.bcc())];
    for (kind, list) in lists {
        for m in list.into_iter().flat_map(|l| l.mailboxes()) {
            let (name, email) = (m.name().unwrap_or_default().to_owned(), m.address().unwrap_or_default().to_owned());
            if !name.is_empty() || !email.is_empty() {
                out.recipients.push(AssociatedRecipient { kind, name, email });
            }
        }
    }
    for p in msg.attachments() {
        let is_message = p.is_message();
        let content_type = if is_message {
            "message/rfc822".to_owned()
        } else {
            p.content_type().map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream"))).unwrap_or_else(|| "application/octet-stream".into())
        };
        let data = if is_message { p.raw_body().to_vec() } else { p.decoded().into_owned() };
        out.attachments.push(AssociatedAttachment { file_name: p.attachment_name().unwrap_or_default().to_owned(), content_type, data });
    }
    out
}
