//! The stored message size, `PidTagMessageSize` (0x0E08): the one size every protocol reports for an item (EWS `Size`,
//! IMAP `RFC822.SIZE`, POP `LIST`/`STAT`, the OWA Size sort, the ActiveSync quota check).
//!
//! The store keeps that column as the running sum of the sizes of everything saved
//! with the message: `ObjectPropertyBag.SetPhysicalColumn` / `PropertyBag.SetBlobProperty` add
//! `ValueTypeHelper.ValueSize(property)` deltas (`TopMessage.OnColumnChanged`, `OnPropertyChanged`), so the size is the
//! sum of the sizes of the properties the message was converted to. The per-property accounting of a real mailbox is the
//! store's own native code, and exmail does not materialise every property: the formula below is fitted to what the lab
//! Exchange reports (`item:Size` through EWS, stable between reads), one variable at a time.
//!
//! Measured on the lab (MIME delivered with `CreateItem`/`MimeContent`; text of `a` characters; the base message has the
//! headers From/To/Subject/Date/Message-ID/MIME-Version/Content-Type, 207 header bytes, one 21 character recipient and
//! the subject `ZZ s`). lab = Exchange SE 15.2.2562.57, the last column is this module's value for the same message:
//!
//! | variable                                  | lab size                                            | model |
//! |-------------------------------------------|-----------------------------------------------------|-------|
//! | text body 0, 1, 20, 100, 255 characters   | 2900, 2905, 2983, 3304, 3925                        | 4 bytes a character up to 255 (body UTF-16 + preview) |
//! | text body 256, 300, 500, 900 characters   | 3926, 4016, 4423, 5217                              | then 2 bytes a character |
//! | text body 1000, 3000, 5000, 10000         | 5559, 9557, 13564, 23561                            | +140 once the body has 1000 characters |
//! | HTML-only body, 0 / 100 / 255 / 1000 chars| 2969, 3273, 3739, 4628                              | text + 3 * markup + 2 * preview + 48 (+140 from 1000 bytes) |
//! | HTML-only 1000+ bytes (993 -> 1000)       | 4483 -> 4621                                        | +140 at 1000 bytes |
//! | text + HTML alternatives (text n = 100)   | 3526 (text only: 3304)                              | text body + 180 (the lab's HTML grows 0.04 a character for repeated text) |
//! | one header byte                           | X-header of 100 / 1000 bytes: +328 / +3043          | 3 bytes (transport headers UTF-16 + internet headers) |
//! | one subject character                     | 7 a character up to 255 characters, then 3          | 3 (header) + 4 (two UTF-16 properties), capped at 255 |
//! | one recipient address of 21/30/40/60 chars| +0 / +118 / +248 / +511                             | 13 a character (3 header, 6 SMTP address, 4 display name) |
//! | one more recipient (30 characters)        | +553, +540                                          | 151 + the characters |
//! | one attachment, 4 .. 5000 bytes           | 4023 .. 9019 (content + 1087 + 6.6 a name character)| 1054 + 53/8 * name + content |
//! | the second / third attachment (100 bytes) | +624, +610                                          | 475 + 53/8 * name + content |
//! | attachment of 0, 1, 2, 3 bytes            | 3493, 3495, 3497, 3499                              | 2 * content - 526 (kept inside the row) |
//!
//! A message that came through the transport (a `Received` or `X-MS-Exchange-*` header; lab: sent from the other mailbox)
//! is sized with its own base (1805), a recipient row 276 larger, attachments 918 / 230 and a smaller fixed HTML part:
//! plain 7007 (header block 1513), + a second recipient 732, + one 200 byte attachment 1067, text of 1000 characters 9576.
//! State (read at list time): a flagged message +96, the first category +608 and each further one +17; read/unread, a
//! high importance and `PidTagLastVerbExecuted` change nothing or a few bytes.
//!
//! A message made from properties (EWS `CreateItem` without `MimeContent`) has no transport headers in the lab (empty
//! body 1881, 4 bytes a character up to 255, no 1000 character step, 1 byte an attachment byte); exmail keeps the MIME it
//! generates for those and so sizes it as MIME (residual: +1140 .. +1570 over the lab, the generated header block). Items without MIME (the sum of `props_base`) are sized as
//! the lab does by class: an appointment 4231 (bare) / 5852 (body of 500 characters, location), a contact 1313 / 1722
//! (name, company, e-mail, phone), a task 1187 / 1239.
//!
//! `item.size` keeps the length of the MIME blob (fetching, quota usage); the value here is stored next to it in
//! `item.msg_size` (migration 0027) when the item is written, and rows from before the migration are filled in by
//! [`Store::backfill_message_sizes`]. Until then readers see `size`. Rows that already have a stored base keep the value
//! of the formula they were written with.

use crate::{Flags, Item, Result, Store};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

/// A message without body, recipients or attachments, before its header bytes and subject.
const BASE: i64 = 1915;
/// A message made from properties: no transport headers, so the base is smaller; one address character costs 12 bytes,
/// a further recipient a few bytes, and a non-empty body has a property of its own.
const PROPERTY_BASE: i64 = 1456;
const PROPERTY_ADDRESS_CHAR: i64 = 12;
const PROPERTY_NEXT_RECIPIENT: i64 = 8;
const PROPERTY_BODY: i64 = 10;
/// An attachment of such a message (lab: a.txt of 0 / 100 / 5000 bytes +168 / +268 / +5192; a second and third one of 100 bytes +267 / +256).
const PROPERTY_ATTACHMENT_FIRST: i64 = 135;
const PROPERTY_ATTACHMENT_NEXT: i64 = 125;
/// A message that came through the transport (its header block has `Received` headers): the base, each recipient (a
/// resolved one has a display name and more properties) and the attachments differ from a message imported with
/// `CreateItem`/`MimeContent` (lab, SMTP-delivered from the other mailbox: 7007 for a plain message whose header block
/// was 1513 bytes; +732 for a second recipient; first attachment 918 + name + content, the next 230 + name + content).
const BASE_DELIVERED: i64 = 1805;
const RECIPIENT_DELIVERED: i64 = 276;
const ATTACHMENT_FIRST_DELIVERED: i64 = 918;
const ATTACHMENT_NEXT_DELIVERED: i64 = 230;
/// An HTML-only message that came through the transport: the fixed part is 8 (lab: 50 characters in `<html><body><p>..</p></body></html>` +67 over plain text, the same
/// with an `<img src=..>` of 45 bytes +143 more, 200 characters -75 from plain text).
const HTML_ONLY_DELIVERED: i64 = 8;
/// Bytes of the stored size for each byte of the header block (the transport headers as UTF-16, the internet headers).
const HEADER_BYTE: i64 = 3;
/// Bytes for each subject character beyond the header (`PidTagSubject`, `PidTagNormalizedSubject`), up to [`SUBJECT_CAP`].
const SUBJECT_CHAR: i64 = 4;
const SUBJECT_CAP: i64 = 255;
/// A recipient table row, plus [`ADDRESS_CHAR`] for each address character and [`NAME_CHAR`] for each display name character.
const RECIPIENT: i64 = 151;
const ADDRESS_CHAR: i64 = 6;
const NAME_CHAR: i64 = 4;
/// `PidTagBodyPreview`: at most 255 characters, as UTF-16.
const PREVIEW: i64 = 255;
/// A body of this many characters is stored as a long value (a separate stream).
const LONG_BODY: i64 = 1000;
const LONG_VALUE: i64 = 140;
/// The extra properties of a message with text and HTML alternatives, and of an HTML-only message.
const ALTERNATIVE: i64 = 180;
const HTML_ONLY: i64 = 48;
/// Bytes for each byte of HTML markup (the bytes that are not text); the text counts one byte a character.
const MARKUP: i64 = 3;
/// An attachment-table row: the first one of a message, each next one, plus 53/8 bytes for each character of its name.
const ATTACHMENT_FIRST: i64 = 1054;
const ATTACHMENT_NEXT: i64 = 475;
const ATTACHMENT_NAME_CHAR_EIGHTHS: i64 = 53;
/// Content of less than four bytes is part of the row, at two bytes a byte (this much less than the separate stream).
const ATTACHMENT_SMALL: i64 = 526;
/// `PidTagLastVerbExecuted` / `PidTagLastVerbExecutionTime`, set on an answered or forwarded message.
const VERB: i64 = 300;
/// The calendar properties of a meeting message (`PidTagStartDate`, `PidTagEndDate`, `PidTagOrganizer`, ...).
const MEETING: i64 = 1800;
/// The categories (`PidNameKeywords`): the property with its first entry, and each further entry (lab: 1 category
/// +608, a second one of 5 characters +17), by count so the listing SQL can sum it.
const CATEGORY_FIRST: i64 = 608;
const CATEGORY: i64 = 17;
/// The follow-up flag properties of a flagged message (lab: +96).
const FLAGGED: i64 = 96;

/// The size of what depends on the flags and categories alone (the last-verb properties, the categories), added to the
/// stored base at read time so a flag change needs no recomputation.
pub fn state(flags: Flags, keywords: usize) -> i64 {
    let verb = if flags.contains(Flags::ANSWERED) || flags.contains(Flags::FORWARDED) {
        VERB
    } else {
        0
    };
    let flagged = if flags.contains(Flags::FLAGGED) {
        FLAGGED
    } else {
        0
    };
    let categories = if keywords == 0 {
        0
    } else {
        CATEGORY_FIRST + CATEGORY * (keywords as i64 - 1)
    };
    verb + flagged + categories
}

/// The stored message size of an item: its `msg_size` base plus [`state`]; an item that has no base yet reports its
/// stored form (`size`).
pub fn total(base: Option<i64>, size: i64, flags: Flags, keywords: usize) -> i64 {
    base.map_or(size, |b| b + state(flags, keywords))
}

/// [`total`] of a loaded item, from a base read by [`Store::message_sizes`] or `None`.
pub fn of_item(item: &Item, base: Option<i64>) -> i64 {
    total(base, item.size, item.flags, item.keywords.len())
}

/// The base size of a message with MIME content, fitted to the lab (table above).
///
/// The raw MIME is not what the store sizes; it keeps the properties the message was converted to: the header block
/// twice, the subject in two more UTF-16 properties, a recipient-table row per To/Cc/Bcc address, the body (text as UTF-16
/// plus the preview, or HTML as bytes plus the preview) and an attachment-table row with the decoded content.
pub fn mime_base(raw: &[u8], item_class: &str) -> i64 {
    base_of(raw, item_class, false)
}

/// The base size of a message made from properties (EWS `CreateItem` without `MimeContent`) whose MIME the server
/// generated: the lab keeps no transport headers for it (lab: a subject of 4 characters 1472, +4 a subject character, a
/// body of 100 / 200 / 300 / 1000 / 5000 characters +409 / +810 / +1122 / +2530 / +10536 with no long-value step, one
/// recipient address of 10 / 21 / 30 characters +273 / +405 / +482, each further one a few bytes).
pub fn property_base(raw: &[u8], item_class: &str) -> i64 {
    base_of(raw, item_class, true)
}

fn base_of(raw: &[u8], item_class: &str, from_props: bool) -> i64 {
    let Some(msg) = mail_parser::MessageParser::default().parse(raw) else {
        return raw.len() as i64;
    };
    let header = &raw[..header_end(raw)];
    // Transport stamps: the `Received` and `X-MS-Exchange-*` headers.
    let delivered = header.starts_with(b"Received:")
        || header.windows(11).any(|w| w == b"\nReceived: ")
        || header.windows(15).any(|w| w == b"\nX-MS-Exchange-");
    let mut size = if from_props {
        PROPERTY_BASE
    } else {
        (if delivered { BASE_DELIVERED } else { BASE }) + HEADER_BYTE * stored_header_len(header)
    };
    let delivered = delivered && !from_props;
    size += SUBJECT_CHAR * (msg.subject().map_or(0, utf16_len)).min(SUBJECT_CAP);
    let mut recipients = 0;
    for list in [msg.to(), msg.cc(), msg.bcc()].into_iter().flatten() {
        for m in list.mailboxes() {
            let Some(addr) = m.address() else { continue };
            recipients += 1;
            if from_props {
                size += if recipients == 1 {
                    RECIPIENT + PROPERTY_ADDRESS_CHAR * utf16_len(addr)
                } else {
                    PROPERTY_NEXT_RECIPIENT
                };
                continue;
            }
            size += RECIPIENT
                + if delivered { RECIPIENT_DELIVERED } else { 0 }
                + ADDRESS_CHAR * utf16_len(addr)
                + NAME_CHAR * utf16_len(m.name().filter(|n| !n.is_empty()).unwrap_or(addr));
        }
    }
    let has_html = msg
        .html_body()
        .any(|p| matches!(p.kind(), mail_parser::PartKind::Html));
    let has_text = msg
        .text_body()
        .any(|p| matches!(p.kind(), mail_parser::PartKind::Text));
    let text_len = if has_text {
        msg.body_text(0)
            .map_or(0, |t| utf16_len(t.trim_end_matches(['\r', '\n'])))
    } else {
        0
    };
    size += match (has_text, has_html) {
        (_, false) => text_body(text_len, from_props),
        (true, true) => text_body(text_len, from_props) + ALTERNATIVE,
        (false, true) => {
            let html = msg.body_html(0).unwrap_or_default();
            let html = html.trim_end_matches(['\r', '\n']);
            let long = if html.len() as i64 >= LONG_BODY && !from_props {
                LONG_VALUE
            } else {
                0
            };
            let text = text_of_html_len(html);
            let markup = (html.len() as i64 - text).max(0);
            text + MARKUP * markup
                + 2 * text.min(PREVIEW)
                + if delivered {
                    HTML_ONLY_DELIVERED
                } else {
                    HTML_ONLY
                }
                + long
        }
    };
    // The iTIP part of a meeting message is converted to properties, not kept as an attachment.
    let mut calendar = false;
    let mut first = true;
    for p in msg.attachments() {
        let ct = p.content_type();
        let is_itip = ct.is_some_and(|c| {
            c.ctype().eq_ignore_ascii_case("text")
                && c.subtype()
                    .is_some_and(|s| s.eq_ignore_ascii_case("calendar"))
                && c.attribute("method").is_some()
        });
        if is_itip {
            calendar = true;
            continue;
        }
        let content = p.decoded_len() as i64;
        let name = p.attachment_name().map_or(0, utf16_len);
        size += match (first, delivered) {
            _ if from_props => {
                if first {
                    PROPERTY_ATTACHMENT_FIRST
                } else {
                    PROPERTY_ATTACHMENT_NEXT
                }
            }
            (true, false) => ATTACHMENT_FIRST,
            (false, false) => ATTACHMENT_NEXT,
            (true, true) => ATTACHMENT_FIRST_DELIVERED,
            (false, true) => ATTACHMENT_NEXT_DELIVERED,
        } + ATTACHMENT_NAME_CHAR_EIGHTHS * name / 8;
        size += if content < 4 && !from_props {
            2 * content - ATTACHMENT_SMALL
        } else {
            content
        };
        first = false;
    }
    if calendar
        || item_class
            .to_ascii_lowercase()
            .starts_with("ipm.schedule.meeting.")
    {
        size += MEETING;
    }
    size
}

/// The text body: UTF-16 plus the preview, and a long value from 1000 characters.
fn text_body(chars: i64, from_props: bool) -> i64 {
    // A message made from properties has no long-value step and a body property of its own (+10).
    2 * chars
        + 2 * chars.min(PREVIEW)
        + if from_props {
            if chars > 0 { PROPERTY_BODY } else { 0 }
        } else if chars >= LONG_BODY {
            LONG_VALUE
        } else {
            0
        }
}

fn utf16_len(s: &str) -> i64 {
    s.encode_utf16().count() as i64
}

/// The characters of an HTML body outside its tags (what the preview is made from).
fn text_of_html_len(html: &str) -> i64 {
    let mut in_tag = false;
    let mut n = 0;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => n += c.len_utf16() as i64,
            _ => {}
        }
    }
    n
}

/// The header bytes the store keeps as transport/internet headers: `Importance` is converted to `PidTagImportance`
/// (a 4 byte value) and not kept as header text.
fn stored_header_len(header: &[u8]) -> i64 {
    let mut n = header.len();
    for line in header.split(|&b| b == b'\n') {
        if line.len() >= 11 && line[..11].eq_ignore_ascii_case(b"Importance:") {
            n -= line.len() + 1;
        }
    }
    n as i64
}

/// The bytes before the empty line that ends the header block.
fn header_end(raw: &[u8]) -> usize {
    raw.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .or_else(|| raw.windows(2).position(|w| w == b"\n\n"))
        .unwrap_or(raw.len())
}

/// What an item without MIME (appointment, contact, task, note) has beyond its property values, by kind (lab: a bare
/// appointment 4231 where the values sum to 480, a contact 1313 / 156, a task 1187 / 166). The kind is told by the
/// properties only the model of that kind always writes (`ex_pim`).
fn kind_overhead(props: &Value) -> i64 {
    let Some(o) = props.as_object() else { return 0 };
    if o.contains_key("all_day") {
        3770
    } else if o.contains_key("regenerate") {
        1000
    } else if o.contains_key("birthday") {
        1250
    } else {
        0
    }
}

/// The base size of an item without MIME (appointment, contact, task, note): the sum of the sizes of its property
/// values, which is what the store sums for a message saved with properties only (`ValueTypeHelper.ValueSize`:
/// a string is UTF-16 with its terminator, an integer 4 or 8 bytes, a boolean 2, binary its length), the preview of its
/// body (at most 255 characters as UTF-16) and the overhead of its kind.
pub fn props_base(subject: &str, props: &Value) -> i64 {
    let preview = props
        .get("body")
        .and_then(|b| b.get("text"))
        .and_then(Value::as_str)
        .map_or(0, |t| 2 * utf16_len(t).min(PREVIEW));
    string_size(subject) + value_size(props) + preview + kind_overhead(props)
}

fn string_size(s: &str) -> i64 {
    2 * (s.encode_utf16().count() as i64 + 1)
}

fn value_size(v: &Value) -> i64 {
    match v {
        Value::Null => 0,
        Value::Bool(_) => 2,
        Value::Number(n) => {
            if n.as_i64().is_some_and(|i| i32::try_from(i).is_ok()) {
                4
            } else {
                8
            }
        }
        Value::String(s) => string_size(s),
        Value::Array(a) => a.iter().map(value_size).sum(),
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| {
                if v.is_null() {
                    0
                } else {
                    string_size(k) + value_size(v)
                }
            })
            .sum(),
    }
}

/// SQL for the size a listing reports (`msg_size` plus the flag and category terms of [`state`]); the numbers are
/// those of [`Flags::ANSWERED`] | [`Flags::FORWARDED`] (34), [`Flags::FLAGGED`] (4), [`VERB`], [`FLAGGED`], [`CATEGORY_FIRST`]
/// and [`CATEGORY`].
macro_rules! size_sql {
    () => {
        "CASE WHEN msg_size IS NULL THEN size ELSE msg_size + (CASE WHEN (flags & 34) != 0 THEN 300 ELSE 0 END) + (CASE WHEN (flags & 4) != 0 THEN 96 ELSE 0 END) \
         + (CASE WHEN keywords = '[]' THEN 0 ELSE 608 + 17 * (json_array_length(keywords) - 1) END) END"
    };
}
pub(crate) use size_sql;

impl Store {
    /// The stored message size (`PidTagMessageSize`) of items of an account, by id; an id that is not the account's
    /// is absent.
    pub async fn message_sizes(&self, account_id: i64, ids: &[i64]) -> Result<HashMap<i64, i64>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let rows: Vec<(i64, i64)> = sqlx::query_as(concat!(
            "SELECT id, ",
            size_sql!(),
            // `+account_id`: the rows are found by their ids (primary key), not by walking the account's index (which made
            // every call cost a scan of the mailbox).
            " FROM item WHERE +account_id = ? AND id IN (SELECT value FROM json_each(?))"
        ))
        .bind(account_id)
        .bind(serde_json::to_string(ids)?)
        .fetch_all(self.pool())
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// The sum of the stored message sizes of the normal messages of a folder (`PidTagMessageSize` of a folder).
    pub async fn folder_message_size(&self, account_id: i64, folder_id: i64) -> Result<i64> {
        let (n,): (i64,) = sqlx::query_as(concat!(
            "SELECT COALESCE(SUM(",
            size_sql!(),
            "), 0) FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0"
        ))
        .bind(account_id)
        .bind(folder_id)
        .fetch_one(self.pool())
        .await?;
        Ok(n)
    }

    /// The stored message size (`PidTagMessageSize`) of one item.
    pub async fn message_size(&self, account_id: i64, item_id: i64) -> Result<i64> {
        self.message_sizes(account_id, &[item_id])
            .await?
            .remove(&item_id)
            .ok_or(crate::Error::NotFound)
    }

    /// Stores the base size of one item (a message made from properties, [`property_base`]); later writes of its MIME
    /// size it as MIME again.
    pub async fn set_message_base(&self, account_id: i64, item_id: i64, base: i64) -> Result<()> {
        let mut tx = self.begin_write().await?;
        sqlx::query("UPDATE item SET msg_size = ? WHERE account_id = ? AND id = ?")
            .bind(base)
            .bind(account_id)
            .bind(item_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Stores the base size of up to `limit` items that have none; returns how many it did.
    pub async fn backfill_message_sizes(&self, limit: i64) -> Result<usize> {
        let rows: Vec<(i64, String, Option<String>, String, String)> =
            sqlx::query_as("SELECT id, item_class, blob, subject, props FROM item WHERE msg_size IS NULL ORDER BY id LIMIT ?").bind(limit).fetch_all(self.pool()).await?;
        if rows.is_empty() {
            return Ok(0);
        }
        let mut sizes = Vec::with_capacity(rows.len());
        for (id, class, blob, subject, props) in rows {
            let size = match blob {
                Some(hash) => match self.blobs().get(&hash).await {
                    Ok(raw) => mime_base(&raw, &class),
                    Err(_) => continue,
                },
                None => props_base(
                    &subject,
                    &serde_json::from_str(&props).unwrap_or(Value::Null),
                ),
            };
            sizes.push((id, size));
        }
        let mut tx = self.begin_write().await?;
        let mut n = 0;
        for (id, size) in sizes {
            n += sqlx::query("UPDATE item SET msg_size = ? WHERE id = ? AND msg_size IS NULL")
                .bind(size)
                .bind(id)
                .execute(&mut *tx)
                .await?
                .rows_affected() as usize;
        }
        tx.commit().await?;
        Ok(n)
    }

    pub(crate) fn spawn_message_size_backfill(&self) {
        let store = self.clone();
        tokio::spawn(async move {
            loop {
                if store.pool().is_closed() {
                    return;
                }
                match store.backfill_message_sizes(100).await {
                    Ok(0) => tokio::time::sleep(Duration::from_secs(60)).await,
                    Ok(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                    Err(e) => {
                        tracing::warn!(error = %e, "storing message sizes failed; retrying");
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                }
            }
        });
    }
}

/// Sets `item.msg_size` for an item just written (the same transaction).
pub(crate) async fn put(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    item_id: i64,
    base: i64,
) -> Result<()> {
    sqlx::query("UPDATE item SET msg_size = ? WHERE id = ?")
        .bind(base)
        .bind(item_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sql_terms_are_the_constants() {
        assert_eq!(Flags::ANSWERED.0 | Flags::FORWARDED.0, 34);
        assert_eq!(Flags::FLAGGED.0, 4);
        assert_eq!(
            (VERB, FLAGGED, CATEGORY_FIRST, CATEGORY),
            (300, 96, 608, 17)
        );
    }

    fn plain(body: &str) -> Vec<u8> {
        format!("From: zzfrom@zz.example.org\r\nTo: zzrcpt@zz.example.org\r\nSubject: ZZ s\r\nDate: Mon, 01 Jan 2029 10:00:00 +0000\r\nMessage-ID: <zz-cal@zz.example.org>\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n").into_bytes()
    }

    /// Sizes the lab reported for these messages (`item:Size`, see the table above); the formula is within the 8 byte
    /// alignment of the store's own accounting of them.
    #[test]
    fn mime_messages_are_sized_like_the_lab() {
        for (n, lab) in [
            (0, 2900),
            (1, 2905),
            (20, 2983),
            (100, 3304),
            (255, 3925),
            (300, 4016),
            (1000, 5559),
            (5000, 13564),
        ] {
            let got = mime_base(&plain(&"a".repeat(n)), "IPM.Note");
            assert!((got - lab).abs() <= 12, "body of {n}: lab {lab}, got {got}");
        }
    }

    /// Sizes the lab reported for messages made from properties (EWS `CreateItem` without `MimeContent`).
    #[test]
    fn property_messages_are_sized_like_the_lab() {
        let mime = |subject: &str, rcpt: &str, body: &str| {
            format!("From: a@zz.example.org\r\nTo: {rcpt}\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n").into_bytes()
        };
        for (subject, rcpt, body, lab) in [
            ("ZZ s", "", 0, 1472),
            ("ZZ s", "", 100, 1881),
            ("ZZ s", "", 1000, 4002),
            ("ZZ s", "zzrcpt@zz.example.org", 0, 1877),
        ] {
            let r = if rcpt.is_empty() {
                "b@zz.example.org".to_owned()
            } else {
                rcpt.to_owned()
            };
            let got = property_base(&mime(subject, &r, &"a".repeat(body)), "IPM.Note")
                - if rcpt.is_empty() {
                    RECIPIENT + PROPERTY_ADDRESS_CHAR * 16
                } else {
                    0
                };
            assert!(
                (got - lab).abs() <= 24,
                "{subject} {rcpt} {body}: lab {lab}, got {got}"
            );
        }
    }

    #[test]
    fn flags_and_categories_are_added_at_read_time() {
        let base = mime_base(&plain("hello"), "IPM.Note");
        assert_eq!(
            total(Some(base), 10, Flags::SEEN.with(Flags::ANSWERED), 2),
            base + VERB + CATEGORY_FIRST + CATEGORY
        );
        assert_eq!(total(None, 10, Flags::SEEN, 0), 10);
    }

    #[test]
    fn a_property_item_is_the_sum_of_its_values() {
        let p = serde_json::json!({ "a": "xy", "n": 5, "b": true });
        assert_eq!(props_base("s", &p), 4 + (4 + 6) + (4 + 4) + (4 + 2));
        // The overhead of a kind and the preview of the body.
        let appt = serde_json::json!({ "all_day": false, "body": { "kind": "text", "text": "x".repeat(500) } });
        assert!(props_base("s", &appt) > 3770 + 510 + 1000);
    }
}
