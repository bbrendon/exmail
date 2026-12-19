//! The self-contained item ServerId of EAS 16.1.
//!
//! Below 16.1
//! the id is the `ItemIdMapping` text `<collection>:<n>`. The lab (16.1) answers e.g.
//! `YHunY5vDTUmnbtte2HDBNQAAAAABDGB7p2Obw01Jp27bXthwwTUAAACYHX41` (60 characters).
//!
//! The id carries the store folder and item ids as the two counters, with a GUID of the mailbox in front of each.

use base64::Engine as _;
use sha2::{Digest, Sha256};

/// A counter is 6 bytes.
const MAX_COUNTER: i64 = (1 << 48) - 1;

/// The replica GUID of an account's long-term ids (stable, derived from the account id).
fn guid(account_id: i64) -> [u8; 16] {
    let mut h = Sha256::new();
    h.update(b"exmail-eas-ltid\0");
    h.update(account_id.to_be_bytes());
    let mut g = [0u8; 16];
    g.copy_from_slice(&h.finalize()[..16]);
    g[6] = (g[6] & 0x0f) | 0x40;
    g[8] = (g[8] & 0x3f) | 0x80;
    g
}

/// `UrlTokenEncode`: URL-safe base64 without padding, then the number of padding characters as a digit.
fn url_token_encode(bytes: &[u8]) -> String {
    let std = base64::engine::general_purpose::STANDARD.encode(bytes);
    let pad = std.bytes().rev().take_while(|b| *b == b'=').count();
    let mut out: String = std.trim_end_matches('=').chars().map(|c| match c {
        '+' => '-',
        '/' => '_',
        c => c,
    }).collect();
    out.push(char::from(b'0' + pad as u8));
    out
}

fn url_token_decode(s: &str) -> Option<Vec<u8>> {
    let (body, pad) = s.split_at(s.len().checked_sub(1)?);
    let pad = usize::from(pad.as_bytes()[0].checked_sub(b'0').filter(|d| *d <= 2)?);
    let mut std: String = body.chars().map(|c| match c {
        '-' => '+',
        '_' => '/',
        c => c,
    }).collect();
    std.extend(std::iter::repeat_n('=', pad));
    base64::engine::general_purpose::STANDARD.decode(std).ok()
}

/// The ServerId of the item `item_id` of folder `folder_id`; `None` when an id does not fit the 6-byte counter.
pub fn encode(account_id: i64, folder_id: i64, item_id: i64) -> Option<String> {
    if !(0..=MAX_COUNTER).contains(&folder_id) || !(0..=MAX_COUNTER).contains(&item_id) {
        return None;
    }
    let g = guid(account_id);
    let mut raw = Vec::with_capacity(44);
    for counter in [folder_id, item_id] {
        raw.extend_from_slice(&g);
        raw.extend_from_slice(&(counter as u64).to_be_bytes()[2..]);
    }
    Some(url_token_encode(&raw))
}

/// `(folder id, item id)` of a ServerId made by [`encode`]; `None` for anything else, including another mailbox's id
/// (`PersistentIdParsingException`: not 44 bytes, or a replica the store does not know).
pub fn decode(account_id: i64, sid: &str) -> Option<(i64, i64)> {
    if sid.len() != 60 {
        return None;
    }
    let raw = url_token_decode(sid)?;
    if raw.len() != 44 {
        return None;
    }
    let g = guid(account_id);
    if raw[..16] != g || raw[22..38] != g {
        return None;
    }
    let counter = |b: &[u8]| {
        let mut v = [0u8; 8];
        v[2..].copy_from_slice(b);
        i64::try_from(u64::from_be_bytes(v)).ok()
    };
    Some((counter(&raw[16..22])?, counter(&raw[38..44])?))
}

/// What a command that names an item by `(CollectionId, ServerId)` finds.
pub struct Found {
    pub item: ex_store::Item,
    pub folder: ex_store::Folder,
    /// Folder `short` id of the item (the collection of the request for a `<short>:<n>` id).
    pub short: String,
}

/// Finds the item a `(CollectionId, ServerId)` pair names: a `<short>:<n>` id must belong to the collection it is sent with
/// (unknown collection, other collection, unknown `n`: `None`); from 16.1 a self-contained id names the store item
/// itself, so an unknown or mismatching CollectionId does not matter.
pub async fn find_item(ctx: &crate::Ctx, collection: &str, sid: &str) -> Result<Option<Found>, crate::Fail> {
    if sid.contains(':') {
        let Some(folder) = crate::folders::resolve(ctx, collection).await? else { return Ok(None) };
        let Some((item_id, _)) = ctx.dev.item_for_sid(collection, sid, ctx.version).await? else { return Ok(None) };
        return match ctx.store().item(ctx.aid(), item_id).await {
            Ok(item) if item.folder_id == folder.id => Ok(Some(Found { item, folder, short: collection.to_owned() })),
            Ok(_) | Err(ex_store::Error::NotFound) => Ok(None),
            Err(e) => Err(e.into()),
        };
    }
    let Some((folder_id, item_id)) = (ctx.version >= 161).then(|| decode(ctx.aid(), sid)).flatten() else { return Ok(None) };
    let item = match ctx.store().item(ctx.aid(), item_id).await {
        Ok(i) => i,
        Err(ex_store::Error::NotFound) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    // The id holds the long-term ids of the folder and the message; a message that was moved has new ones
    // (lab: MeetingResponse with the id of a request already answered and moved to Deleted Items is Status 2).
    if item.folder_id != folder_id {
        return Ok(None);
    }
    let folder = match ctx.store().folder(ctx.aid(), item.folder_id).await {
        Ok(f) => f,
        Err(ex_store::Error::NotFound) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let short = ctx.dev.ensure_short(folder.id).await?;
    Ok(Some(Found { item, folder, short }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_shape() {
        let sid = encode(7, 14, 123456).unwrap();
        assert_eq!(sid.len(), 60, "{sid}");
        assert!(sid.ends_with('1'));
        assert!(!sid.contains(':'));
        assert_eq!(decode(7, &sid), Some((14, 123456)));
        // another mailbox, a legacy id, garbage and a wrong length
        assert_eq!(decode(8, &sid), None);
        assert_eq!(decode(7, "14:3"), None);
        assert_eq!(decode(7, &sid[1..]), None);
        assert_eq!(decode(7, &"A".repeat(60)), None);
    }

    #[test]
    fn lab_id_shape_decodes_to_44_bytes() {
        let raw = url_token_decode("YHunY5vDTUmnbtte2HDBNQAAAAABDGB7p2Obw01Jp27bXthwwTUAAACYHX41").unwrap();
        assert_eq!(raw.len(), 44);
        assert_eq!(raw[..16], raw[22..38]);
        assert_eq!(url_token_encode(&raw), "YHunY5vDTUmnbtte2HDBNQAAAAABDGB7p2Obw01Jp27bXthwwTUAAACYHX41");
    }
}
