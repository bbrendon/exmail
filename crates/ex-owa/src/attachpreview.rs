//! Attachment previews of the JSON service: `GetAttachmentTextPreview` and `GetAttachmentPreviews`.
//!
//! The Office Web Apps actions (`GetWacAttachmentInfo`, `GetAttachmentInfo`, `GetWacInfo`, `GetWacIframeUrl`,
//! `SynchronizeWacAttachment`) and the attachment data providers (OneDrive, Dropbox, ...) are not served: they need a
//! WAC discovery endpoint (`WacConfiguration`, `Set-OrganizationConfig -WACDiscoveryEndpoint`) and, before the discovery,
//! an OAuth token for the WOPI source; the client asks for them only for the file types `WacViewableFileTypes` lists, which
//! is empty in `GetOwaUserConfiguration` here.

use crate::{Req, actions::Answer, attachments};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_store::Account;
use serde_json::{Value, json};

/// `GetAttachmentTextPreview.TruncateLength`: characters of the file shown without `ShowFullFile`.
const TRUNCATE_LENGTH: usize = 1_048_576;

/// `TextPreviewStatus`.
const STATUS_NOT_FOUND: i64 = 2;
const STATUS_INVALID_REQUEST: i64 = 3;

/// What a `StreamReader` over the attachment sees: its byte order mark picks UTF-8 / UTF-16, otherwise UTF-8 with U+FFFD
/// for what is not valid.
fn decode(data: &[u8]) -> String {
    if let Some(rest) = data.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    let utf16 = |rest: &[u8], le: bool| {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) }).collect();
        String::from_utf16_lossy(&units)
    };
    if let Some(rest) = data.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(rest, true);
    }
    if let Some(rest) = data.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(rest, false);
    }
    String::from_utf8_lossy(data).into_owned()
}

/// The first `max` UTF-16 units of `s` and whether more follows (a pair is not split: the reader's char buffer would cut
/// it, `String.ToString` keeps the lone surrogate; JSON cannot carry one, so the whole pair is dropped).
fn first_units(s: &str, max: usize) -> (String, bool) {
    let mut units = 0;
    let mut end = s.len();
    for (i, c) in s.char_indices() {
        if units + c.len_utf16() > max {
            end = i;
            break;
        }
        units += c.len_utf16();
    }
    (s[..end].to_owned(), end < s.len())
}

fn text_result(content: &str, truncated: bool, status: i64) -> Answer {
    Answer::Json(json!({"Content": content, "Status": status, "Truncated": truncated}))
}

/// `GetAttachmentTextPreview`: the text of an attachment. A missing attachment is `NotFound`, a malformed id
/// `InvalidRequest`; a file the attachment policy blocks has no stream, which the command does not handle (a fault).
pub(crate) async fn get_text_preview(r: &Req, acct: &Account, req: &Value) -> Answer {
    let Some(q) = req.get("textPreviewRequest").filter(|v| v.is_object()) else {
        return Answer::FaultOwned("ArgumentNullException", "Value cannot be null.\r\nParameter name: requestReceived".into());
    };
    let Some(id) = q["AttachmentId"].as_str() else {
        return Answer::FaultOwned("ArgumentNullException", "Value cannot be null.\r\nParameter name: requestReceived.AttachmentId".into());
    };
    let full = q["ShowFullFile"].as_bool().unwrap_or(false);
    let f = match attachments::fetch(r, acct, id).await {
        Ok(f) => f,
        // `fetch` answers 404 for what `ObjectNotFoundException` stands for; a malformed id is its fault.
        Err(resp) if resp.status() == axum::http::StatusCode::NOT_FOUND => return text_result("", false, STATUS_NOT_FOUND),
        Err(_) => return text_result("", false, STATUS_INVALID_REQUEST),
    };
    if attachments::is_blocked(&f, crate::boot::is_public_logon(r)) {
        return Answer::FaultOwned("ArgumentNullException", "Value cannot be null.\r\nParameter name: stream".into());
    }
    let text = decode(&f.data);
    if full {
        return text_result(&text, false, 0);
    }
    let (content, truncated) = first_units(&text, TRUNCATE_LENGTH);
    text_result(&content, truncated, 0)
}

fn out_of_range(name: &str, v: i64, lo: i64, hi: i64) -> Answer {
    Answer::FaultOwned("ArgumentOutOfRangeException", format!("Specified argument was out of the range of valid values.\r\nParameter name: {name}\r\nActual value was {v}. The valid range is {lo} to {hi}."))
}

/// `GetAttachmentPreviews`: the file previews of conversations. They come from the items of the mailbox's Files folder
/// (`ConversationAttachmentPreviewsLoader.GetFileItemsFromStore`), which only the cloud-side file indexing writes; exmail
/// has none, so no conversation has previews (`HasAttachmentPreviews` false, no `AttachmentPreviews`).
pub(crate) fn get_previews(req: &Value) -> Answer {
    let q = req.get("request").or_else(|| req.get("Body")).unwrap_or(&Value::Null);
    let Some(ids) = q["ConversationIds"].as_array().filter(|l| !l.is_empty()) else {
        return Answer::FaultOwned("ArgumentException", "Value is invalid.\r\nParameter name: conversationIds".into());
    };
    let int = |k: &str, d: i64| q[k].as_i64().unwrap_or(d);
    let (full, files, min) = (int("FullPreviewsPerConversation", 20), int("PreviewsPerConversation", 20), int("MinimumAttachmentSize", 0));
    if !(1..=20).contains(&full) {
        return out_of_range("fullPreviewsPerConversation", full, 1, 20);
    }
    if !(1..=100).contains(&files) {
        return out_of_range("filesPerConversation", files, 1, 100);
    }
    if min < 0 {
        return Answer::FaultOwned("ArgumentOutOfRangeException", format!("Specified argument was out of the range of valid values.\r\nParameter name: minimumFileSizeInBytes\r\nActual value was {min}."));
    }
    if files - full < 0 {
        return Answer::FaultOwned("ArgumentOutOfRangeException", format!("Specified argument was out of the range of valid values.\r\nParameter name: deltaFullVsTotal\r\nActual value was {}.", files - full));
    }
    let mut conversations = Vec::new();
    for id in ids {
        // `IdConverter.EwsIdToConversationId`: a malformed id fails the command, which answers it in `ErrorResults`.
        let Some(raw) = id["Id"].as_str().filter(|s| B64.decode(s).is_ok_and(|b| !b.is_empty())) else {
            return Answer::Json(json!({"ErrorResults": "Microsoft.Exchange.Services.Core.InvalidIdMalformedException: Id is malformed."}));
        };
        conversations.push(json!({"__type": "ConversationType:#Exchange", "ConversationId": {"__type": "ItemId:#Exchange", "Id": raw}, "HasAttachmentPreviews": false}));
    }
    Answer::Json(json!({"Conversations": conversations}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_cut_by_utf16_units() {
        let (s, more) = first_units("ab\u{1F600}cd", 3);
        assert_eq!((s.as_str(), more), ("ab", true));
        let (s, more) = first_units("abc", 3);
        assert_eq!((s.as_str(), more), ("abc", false));
    }

    #[test]
    fn a_byte_order_mark_picks_the_encoding() {
        assert_eq!(decode(b"\xEF\xBB\xBFhi"), "hi");
        assert_eq!(decode(b"\xFF\xFEh\0i\0"), "hi");
        assert_eq!(decode(b"\xFE\xFF\0h\0i"), "hi");
        assert_eq!(decode(b"h\xFFi"), "h\u{FFFD}i");
    }
}
