//! The conversation a delivered message belongs to: `PidTagConversationTopic`, `PidTagConversationIndex` and
//! `PidTagConversationId`.
//!
//! Exchange computes all three when a message is delivered:
//! - `ConversationTopic` is the `NormalizedSubject`: the subject with one leading `Xxx: ` prefix removed
//!   (`Microsoft.Exchange.Server.Storage.LogicalDataModel.PropertySchemaPopulation.SetMessageSubject`, managed twin
//!   `Microsoft.Exchange.Data.Storage.SubjectProperty.ComputeSubjectPrefix`). The prefix is at most four letters
//!   followed by `": "`; a `RE[2]:` style prefix is not stripped. `MessageItem.CalculateConversationTopic` falls back
//!   to it whenever no explicit topic is stored.
//! - `ConversationIndex` is the message's `Thread-Index` header when it has one
//!   (`InboundMimeHeadersParser`, which promotes the base64 value as it is), otherwise a new 22-byte index
//!   (`MessageItem.CoreObjectUpdateConversationIndex` -> `ConversationIndex.CreateNew`: a reserved `1`, the first five
//!   bytes of the FILETIME and a random GUID). ActiveSync exposes the *components* form of it: the five header bytes
//!   followed by the five-byte child blocks (`ConversationIndex.ComponentsToByteArray`).
//! - `ConversationId` is `MD5(UTF-16LE(ConversationTopic.ToUpperInvariant()))`: the topic hash
//!   (`Microsoft.Exchange.Server.Storage.StoreCommonServices.ConversationIdHelpers.FabricateConversationId` ->
//!   `ComputeConversationTopicHash`; the managed twin is `ConversationIdFromIndexProperty.ComputeHashTopic`).
//!
//! exmail stores the index in `item.conv_index` and the id in `item.conv_id`; the topic is a function of the stored
//! subject, so it is computed when it is read. exmail does not run Exchange's Conversation Aggregation assistant, so
//! `ConversationIndexTracking` stays absent and the id is always the topic hash (the `!conversationIndexTracking`
//! branch of `FabricateConversationId`); a reply keeps its `Thread-Index` and therefore its child blocks.

use chrono::{DateTime, Utc};
use md5::{Digest, Md5};

/// Exchange caps `NormalizedSubject` at 1024 UTF-16 code units (`SetMessageNormalizedSubject`).
const MAX_TOPIC_UNITS: usize = 1024;

/// Longest `Thread-Index` decoded into a stored conversation index. A base64 MIME header is bounded by the message
/// size, but a conversation index is a few bytes per reply: anything larger is refused rather than allocated.
const MAX_INDEX: usize = 64 * 1024;

/// `PidTagConversationTopic`: the subject without one reply / forward prefix.
///
pub fn topic(subject: &str) -> String {
    // Exchange indexes a UTF-16 string (`string.Length`/`string[i]`), so work on code units too.
    let units: Vec<u16> = subject.encode_utf16().collect();
    let mut cut = None;
    for i in 0..units.len().min(4) {
        if units[i] == u16::from(b':') && i + 1 < units.len() && units[i + 1] == u16::from(b' ') {
            // `num2 = i + 1`; the prefix is `Substring(0, num2 + 1)`, the normalized subject `Substring(num2 + 1)`.
            cut = Some(i + 2);
            break;
        }
        // `char.IsLetter`: a lone surrogate is not a letter.
        if !char::from_u32(u32::from(units[i])).is_some_and(char::is_alphabetic) {
            break;
        }
    }
    let topic: &[u16] = cut.map_or(&units, |c| &units[c..]);
    let mut s = String::from_utf16_lossy(topic);
    // `SetMessageNormalizedSubject` truncates to 1024 code units.
    if s.encode_utf16().count() > MAX_TOPIC_UNITS {
        let capped: Vec<u16> = s.encode_utf16().take(MAX_TOPIC_UNITS).collect();
        s = String::from_utf16_lossy(&capped);
    }
    s
}

/// The 16 bytes that name the conversation of a subject: `PidTagConversationId`.
pub fn id(subject: &str) -> [u8; 16] {
    hash_topic(&topic(subject))
}

/// `ConversationIdHelpers.ComputeConversationTopicHash`: MD5 of the upper-cased topic in UTF-16LE.
pub fn hash_topic(topic: &str) -> [u8; 16] {
    let upper = topic.to_uppercase();
    let mut bytes = Vec::with_capacity(upper.len() * 2);
    for unit in upper.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let digest = Md5::digest(&bytes);
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest);
    out
}

/// `PidTagConversationIndex` of a delivered message.
///
pub fn index(thread_index: Option<&str>, received: DateTime<Utc>) -> Vec<u8> {
    thread_index
        .and_then(decode_thread_index)
        .unwrap_or_else(|| new_index(received))
}

/// A new 22-byte conversation index: reserved `1`, the first five bytes of the FILETIME, a random GUID.
pub fn new_index(received: DateTime<Utc>) -> Vec<u8> {
    let mut out = Vec::with_capacity(22);
    out.push(1);
    out.extend_from_slice(&filetime(received).to_be_bytes()[..5]);
    // .NET `Guid.ToByteArray` is the little-endian field layout, which `Uuid::to_bytes_le` matches.
    out.extend_from_slice(&uuid::Uuid::new_v4().to_bytes_le());
    out
}

/// The index the mailbox store itself stamps on a message saved without one (a calendar item, contact, task or any
/// other item the managed `MessageItem` rule does not cover): the reserved `1`, FILETIME bytes 6..2 little endian
/// (big-endian bytes 1..=5, the top byte dropped) and a random GUID.
/// A meeting request copies this value from its calendar item (`CalendarItemProperties`), which is why the lab's
/// meeting messages begin `Ad2...` while a message made by the managed `ConversationIndex.CreateNew` begins `AQH...`.
pub fn store_index(received: DateTime<Utc>) -> Vec<u8> {
    let mut out = Vec::with_capacity(22);
    out.push(1);
    out.extend_from_slice(&filetime(received).to_be_bytes()[1..6]);
    out.extend_from_slice(&uuid::Uuid::new_v4().to_bytes_le());
    out
}

/// `ConversationIndex.ComponentsToByteArray`: the five header bytes followed by the child blocks, without the GUID.
/// `None` when the bytes are not a conversation index (`ConversationIndex.IsValidConversationIndex`: 22 + 5n bytes).
pub fn components(index: &[u8]) -> Option<Vec<u8>> {
    if !is_valid(index) {
        return None;
    }
    let mut out = Vec::with_capacity(index.len() - 17);
    out.extend_from_slice(&index[1..6]);
    out.extend_from_slice(&index[22..]);
    Some(out)
}

/// `ConversationIndex.IsValidConversationIndex`.
pub fn is_valid(index: &[u8]) -> bool {
    index.len() >= 22 && (index.len() - 22).is_multiple_of(5)
}

/// The decoded `Thread-Index` header, bounded; a malformed or oversized value is treated as absent.
fn decode_thread_index(value: &str) -> Option<Vec<u8>> {
    let compact: String = value.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    if compact.is_empty() || compact.len() > MAX_INDEX {
        return None;
    }
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(compact)
        .ok()?;
    (!bytes.is_empty() && bytes.len() <= MAX_INDEX).then_some(bytes)
}

/// 100-nanosecond intervals since 1601-01-01 (FILETIME), as `DateTime.ToFileTimeUtc`.
fn filetime(t: DateTime<Utc>) -> u64 {
    let ft = (i128::from(t.timestamp()) + 11_644_473_600) * 10_000_000
        + i128::from(t.timestamp_subsec_nanos() / 100);
    ft.clamp(0, i128::from(u64::MAX)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes_do_not_change_the_conversation() {
        // One prefix only: Exchange strips the first `Xxx: ` (up to four letters) and leaves the rest.
        assert_eq!(topic("RE: Fw: x"), "Fw: x");
        assert_eq!(topic("RE: Quarterly plan"), "Quarterly plan");
        assert_eq!(topic("Fwd: Quarterly plan"), "Quarterly plan");
        assert_eq!(topic("AW: Quarterly plan"), "Quarterly plan");
        // The prefix must be letters then ": " within the first four characters.
        assert_eq!(topic("RE[2]: x"), "RE[2]: x");
        assert_eq!(topic("Re:x"), "Re:x");
        assert_eq!(topic("Quarterly plan"), "Quarterly plan");
        // No trimming: Exchange works on the raw subject.
        assert_eq!(topic(" RE: x"), " RE: x");
        assert!(topic("").is_empty());
        // A normalized subject is capped at 1024 UTF-16 code units.
        assert_eq!(topic(&("x ".repeat(2000))).encode_utf16().count(), 1024);
    }

    #[test]
    fn conversation_id_is_the_md5_of_the_upper_cased_utf16_topic() {
        // MD5(UTF-16LE("QUARTERLY PLAN")).
        assert_eq!(
            id("Quarterly plan").as_slice(),
            hex::decode("e1f3d4227634b1aa29dc80d70d84bf67")
                .unwrap()
                .as_slice()
        );
        assert_eq!(id("Re: Quarterly plan"), id("Quarterly plan"));
        assert_eq!(id("RE: Fw: x"), hash_topic("Fw: x"));
        assert_ne!(id("quarterly plan!"), id("quarterly plan"));
    }

    #[test]
    fn a_new_index_is_the_header_and_a_guid() {
        let t = DateTime::parse_from_rfc3339("2026-12-05T21:16:31Z")
            .unwrap()
            .with_timezone(&Utc);
        let idx = new_index(t);
        assert_eq!(idx.len(), 22);
        assert_eq!(idx[0], 1);
        // FILETIME bits 63..24, big endian (ConversationIndex.WriteHeader).
        assert_eq!(&idx[1..6], &[0x01, 0xdd, 0x84, 0xfd, 0xe5]);
        // The five component bytes are the header.
        assert_eq!(components(&idx).unwrap(), &idx[1..6]);
        assert!(is_valid(&idx));
    }

    #[test]
    fn the_store_index_drops_the_top_filetime_byte() {
        let t = DateTime::parse_from_rfc3339("2026-12-05T21:16:31Z")
            .unwrap()
            .with_timezone(&Utc);
        let idx = store_index(t);
        let managed = new_index(t);
        assert_eq!(idx.len(), 22);
        assert_eq!(&idx[1..5], &managed[2..6]);
        assert!(is_valid(&idx));
    }

    #[test]
    fn a_thread_index_is_kept_and_its_components_are_the_header_and_child_blocks() {
        use base64::Engine;
        let mut idx = vec![1u8, 0xdd, 0x84, 0xd9, 0x6e, 0xb7];
        idx.extend_from_slice(&[0xaa; 16]);
        idx.extend_from_slice(&[0x4e, 0xf1, 0xfd, 0x50, 0x01]);
        let header = base64::engine::general_purpose::STANDARD.encode(&idx);
        let t = Utc::now();
        assert_eq!(index(Some(&header), t), idx);
        // Folding whitespace is allowed in the header value.
        let folded = format!("{}\r\n {}", &header[..12], &header[12..]);
        assert_eq!(index(Some(&folded), t), idx);
        assert_eq!(
            components(&index(Some(&header), t)).unwrap(),
            [0xdd, 0x84, 0xd9, 0x6e, 0xb7, 0x4e, 0xf1, 0xfd, 0x50, 0x01]
        );
        // Not a valid index: stored as it is, no components.
        let bad = base64::engine::general_purpose::STANDARD.encode([0u8, 1, 2, 3]);
        assert_eq!(index(Some(&bad), t), vec![0, 1, 2, 3]);
        assert_eq!(components(&index(Some(&bad), t)), None);
        // `Convert.FromBase64String` succeeds, so the three bytes are stored as they are (Exchange's parser does not
        // validate the index); an unparsable or missing header gets a new index.
        assert_eq!(index(Some("AAAA"), t), vec![0, 0, 0]);
        assert_eq!(index(Some("!!!"), t).len(), 22);
        assert_eq!(index(None, t).len(), 22);
    }
}
