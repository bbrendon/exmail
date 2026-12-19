//! Focused / Other: the store side of Exchange's inference classification.
//!
//! Exchange keeps the result on the message as `ItemSchema.InferenceClassification` (`Focused` 0, `Other` 1;
//! EWS `InferenceClassification`, written by `MessageActionManager.SetInferenceClassification`). exmail keeps it in
//! `item.props["InferenceClassification"]`, the key EWS and OWA already read and write. An item without the key is
//! unclassified and counts as Focused: that is the backfill (no startup pass; mail delivered before the feature
//! stays Focused until the user or a sender override moves it).

use crate::{Item, Result, Store};
use serde_json::Value;

/// Key of `Item::props`; `0` Focused, `1` Other.
pub const PROP: &str = "InferenceClassification";

/// Whether the item is classified Other (anything else, unset included, is Focused).
pub fn is_other(item: &Item) -> bool {
    item.props.get(PROP).and_then(Value::as_i64) == Some(1)
}


impl Store {
    /// A page of a folder's listed items classified Other (`other`) or Focused, newest delivery first.
    pub async fn items_page_by_received_class(&self, account_id: i64, folder_id: i64, other: bool, offset: i64, limit: i64) -> Result<Vec<Item>> {
        let ids: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 \
             AND (COALESCE(json_extract(props, '$.InferenceClassification'), 0) = 1) = ? ORDER BY received_at DESC, id DESC LIMIT ? OFFSET ?",
        )
        .bind(account_id)
        .bind(folder_id)
        .bind(other)
        .bind(limit.max(0)).bind(offset.max(0)).fetch_all(self.pool()).await?;
        let mut by_id = self.items_by_ids(account_id, &ids).await?;
        Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
    }

    /// Unread listed items of a folder classified Other (the count on the Other tab).
    pub async fn count_unread_other(&self, account_id: i64, folder_id: i64) -> Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT COUNT(*) FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND (flags & 1) = 0 \
             AND COALESCE(json_extract(props, '$.InferenceClassification'), 0) = 1",
        )
        .bind(account_id).bind(folder_id).fetch_one(self.pool()).await?)
    }

    /// `folder_conversation_last` restricted to the messages of one class.
    pub async fn folder_conversation_last_class(&self, account_id: i64, folder_id: i64, other: bool) -> Result<Option<Vec<([u8; 16], chrono::DateTime<chrono::Utc>)>>> {
        let pending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND conv_id IS NULL)")
            .bind(account_id)
            .bind(folder_id)
            .fetch_one(self.pool())
            .await?;
        if pending {
            return Ok(None);
        }
        let rows: Vec<(Vec<u8>, String)> = sqlx::query_as(
            "SELECT conv_id, MAX(received_at) FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND conv_id IS NOT NULL \
             AND (lower(item_class) LIKE 'ipm.note%' OR lower(item_class) LIKE 'ipm.schedule.meeting%' OR lower(item_class) LIKE 'report.%' OR item_class = '') \
             AND (COALESCE(json_extract(props, '$.InferenceClassification'), 0) = 1) = ? GROUP BY conv_id",
        )
        .bind(account_id)
        .bind(folder_id)
        .bind(other)
        .fetch_all(self.pool())
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for (c, t) in rows {
            let Ok(conv) = <[u8; 16]>::try_from(c) else { continue };
            let at = chrono::DateTime::parse_from_rfc3339(&t.replacen(' ', "T", 1)).map_err(|e| crate::Error::Invalid(format!("received_at {t:?}: {e}")))?;
            out.push((conv, at.with_timezone(&chrono::Utc)));
        }
        Ok(Some(out))
    }

    /// Whether a message in the folder (Sent Items) was addressed to `address`: the To column of the index names it.
    pub async fn folder_has_recipient(&self, account_id: i64, folder_id: i64, address: &str) -> Result<bool> {
        let needle = address.to_ascii_lowercase();
        if needle.is_empty() {
            return Ok(false);
        }
        // `instr` finds the candidates cheaply; the address must be one of the recipients, not a part of another.
        let rows: Vec<String> = sqlx::query_scalar("SELECT to_addrs FROM item WHERE account_id = ? AND folder_id = ? AND instr(lower(to_addrs), ?) > 0 LIMIT 50")
            .bind(account_id)
            .bind(folder_id)
            .bind(&needle)
            .fetch_all(self.pool())
            .await?;
        Ok(rows.iter().any(|r| r.split([',', ';']).any(|a| sender_is(a, &needle))))
    }

    /// The props of the folder's items that mention `address` (contacts are matched by text first, the caller confirms).
    pub async fn folder_props_mentioning(&self, account_id: i64, folder_id: i64, address: &str, limit: i64) -> Result<Vec<Value>> {
        let needle = address.to_ascii_lowercase();
        if needle.is_empty() {
            return Ok(vec![]);
        }
        let rows: Vec<String> = sqlx::query_scalar("SELECT props FROM item WHERE account_id = ? AND folder_id = ? AND instr(lower(props), ?) > 0 LIMIT ?")
            .bind(account_id)
            .bind(folder_id)
            .bind(needle)
            .bind(limit)
            .fetch_all(self.pool())
            .await?;
        Ok(rows.iter().filter_map(|r| serde_json::from_str(r).ok()).collect())
    }

    /// Sets (`Some`) or clears the classification of an item; returns the updated item.
    pub async fn set_item_classification(&self, account_id: i64, item_id: i64, other: Option<bool>) -> Result<Item> {
        let item = self.item(account_id, item_id).await?;
        let mut props = item.props.clone();
        if !props.is_object() {
            props = Value::Object(Default::default());
        }
        let o = props.as_object_mut().expect("object");
        match other {
            Some(v) => o.insert(PROP.into(), Value::from(i64::from(v))),
            None => o.remove(PROP),
        };
        if props == item.props {
            return Ok(item);
        }
        self.update_props(account_id, item_id, &item.subject, &props).await
    }
}

/// The sender overrides ("Always move to Focused / Other") live where Exchange keeps them: the stream of the Inbox's user
/// configuration `Inference.Classification.Overrides` (the FAI message `IPM.Configuration.Inference.Classification.Overrides`,
/// `UserConfigurationTypes.Stream`, `PidTagRoamingBinary` 0x7C09), a `ClassificationOverride.Write` document: bytes
/// version 1 and compatible version 1, an Int32 count, then per override the 16 GUID bytes, an Int32 classification, the
/// sender's SMTP address and display name (.NET `BinaryWriter` strings: 7-bit encoded UTF-8 length, the bytes).
pub const OVERRIDES_CLASS: &str = "IPM.Configuration.Inference.Classification.Overrides";
const TAG_TYPES: u32 = 0x7C06_0003;
const TAG_STREAM: u32 = 0x7C09_0102;
const T_STREAM: i32 = 1;
const MAX_OVERRIDES: usize = 10_000;

/// One override: the sender always goes to Other (`other`) or Focused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassificationOverride {
    pub id: [u8; 16],
    pub other: bool,
    pub address: String,
    pub display_name: String,
}

fn put_string(out: &mut Vec<u8>, s: &str) {
    let mut n = s.len();
    loop {
        let b = (n & 0x7F) as u8;
        n >>= 7;
        if n == 0 {
            out.push(b);
            break;
        }
        out.push(b | 0x80);
    }
    out.extend_from_slice(s.as_bytes());
}

/// `ClassificationOverride.Write`.
pub fn write_overrides(list: &[ClassificationOverride]) -> Vec<u8> {
    let mut out = vec![1u8, 1];
    out.extend_from_slice(&(list.len() as i32).to_le_bytes());
    for o in list {
        out.extend_from_slice(&o.id);
        out.extend_from_slice(&i32::from(o.other).to_le_bytes());
        put_string(&mut out, &o.address);
        put_string(&mut out, &o.display_name);
    }
    out
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        Some(a)
    }
    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn string(&mut self) -> Option<String> {
        let (mut n, mut shift) = (0usize, 0u32);
        loop {
            let b = *self.take(1)?.first()?;
            n |= usize::from(b & 0x7F).checked_shl(shift)?;
            if b & 0x80 == 0 {
                break;
            }
            shift += 7;
            if shift > 28 {
                return None;
            }
        }
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
}

/// `ClassificationOverride.Read`; `None` for a document of another version or a damaged one (Exchange reports and ignores it).
pub fn read_overrides(bytes: &[u8]) -> Option<Vec<ClassificationOverride>> {
    let mut c = Cursor(bytes);
    if *c.take(2)?.first()? != 1 {
        return None;
    }
    let n = usize::try_from(c.i32()?).ok()?;
    if n > MAX_OVERRIDES {
        return None;
    }
    let mut out = Vec::with_capacity(n.min(1024));
    for _ in 0..n {
        let id: [u8; 16] = c.take(16)?.try_into().ok()?;
        let other = match c.i32()? {
            0 => false,
            1 => true,
            _ => return None,
        };
        let (address, display_name) = (c.string()?, c.string()?);
        out.push(ClassificationOverride { id, other, address, display_name });
    }
    Some(out)
}

impl Store {
    /// The Inbox's overrides message (an associated item of that class), if it exists.
    async fn overrides_message(&self, account_id: i64) -> Result<Option<(i64, i64)>> {
        let inbox = self.folder_by_role(account_id, crate::FolderRole::Inbox).await?;
        let id: Option<i64> = sqlx::query_scalar("SELECT id FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) != 0 AND lower(item_class) = lower(?) ORDER BY id LIMIT 1")
            .bind(account_id)
            .bind(inbox.id)
            .bind(OVERRIDES_CLASS)
            .fetch_optional(self.pool())
            .await?;
        Ok(id.map(|i| (i, inbox.id)))
    }

    /// The overrides in the order stored.
    pub async fn classification_override_list(&self, account_id: i64) -> Result<Vec<ClassificationOverride>> {
        let Some((id, _)) = self.overrides_message(account_id).await? else { return Ok(vec![]) };
        let blobs = self.item_overlay(account_id, id).await?;
        // The overlay form of a binary (Nspi dialect): a has-value byte, a 32-bit length and the bytes.
        let Some(v) = blobs.iter().find(|b| b.tag == TAG_STREAM).map(|b| &b.value) else { return Ok(vec![]) };
        let mut c = Cursor(v);
        let doc = (|| {
            c.take(1)?;
            let n = c.i32()?;
            c.take(usize::try_from(n).ok()?)
        })();
        Ok(doc.and_then(read_overrides).unwrap_or_default())
    }

    /// The sender overrides: address (lower case) to `true` for Other, `false` for Focused.
    pub async fn classification_overrides(&self, account_id: i64) -> Result<std::collections::HashMap<String, bool>> {
        Ok(self.classification_override_list(account_id).await?.into_iter().map(|o| (o.address.to_ascii_lowercase(), o.other)).collect())
    }

    /// Sets (`Some(other)`) or removes the override of a sender (one override per address).
    pub async fn set_classification_override(&self, account_id: i64, address: &str, other: Option<bool>) -> Result<()> {
        let address = address.trim();
        if address.is_empty() || address.len() > 320 {
            return Err(crate::Error::Invalid("override address".into()));
        }
        let mut list = self.classification_override_list(account_id).await?;
        let pos = list.iter().position(|o| o.address.eq_ignore_ascii_case(address));
        match (other, pos) {
            (Some(o), Some(i)) => list[i].other = o,
            (Some(o), None) => {
                if list.len() >= MAX_OVERRIDES {
                    return Err(crate::Error::Invalid("too many overrides".into()));
                }
                list.push(ClassificationOverride { id: *uuid::Uuid::new_v4().as_bytes(), other: o, address: address.to_owned(), display_name: address.to_owned() });
            }
            (None, Some(i)) => {
                list.remove(i);
            }
            (None, None) => return Ok(()),
        }
        let mut stream = vec![0xFF];
        let doc = write_overrides(&list);
        stream.extend_from_slice(&(doc.len() as u32).to_le_bytes());
        stream.extend_from_slice(&doc);
        let set = vec![
            crate::PropBlob { tag: TAG_TYPES, value: T_STREAM.to_le_bytes().to_vec() },
            crate::PropBlob { tag: TAG_STREAM, value: stream },
        ];
        match self.overrides_message(account_id).await? {
            Some((id, _)) => {
                self.update_message(account_id, id, crate::MessageUpdate { overlay_set: set, ..Default::default() }).await?;
            }
            None => {
                let inbox = self.folder_by_role(account_id, crate::FolderRole::Inbox).await?;
                self.create_message(account_id, inbox.id, crate::NewMessage { item_class: OVERRIDES_CLASS.into(), associated: true, props: serde_json::json!({}), overlay: set, ..Default::default() }).await?;
            }
        }
        Ok(())
    }
}

/// Most messages one "Always move to ..." reclassifies.
const MAX_SWEEP: i64 = 5000;

impl Store {
    /// Classifies the listed items of a folder from `address`; returns how many changed.
    pub async fn classify_folder_from_sender(&self, account_id: i64, folder_id: i64, address: &str, other: bool) -> Result<usize> {
        let needle = address.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Ok(0);
        }
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM item WHERE account_id = ? AND folder_id = ? AND (flags & 64) = 0 AND instr(lower(from_addr), ?) > 0 LIMIT ?")
            .bind(account_id)
            .bind(folder_id)
            .bind(&needle)
            .bind(MAX_SWEEP)
            .fetch_all(self.pool())
            .await?;
        let mut n = 0;
        for id in ids {
            let item = self.item(account_id, id).await?;
            // `instr` found candidates; the sender must be exactly this address (`ann@x` is not `joann@x`).
            if !sender_is(&item.from_addr, &needle) {
                continue;
            }
            if is_other(&item) != other || item.props.get(PROP).is_none() {
                self.set_item_classification(account_id, id, Some(other)).await?;
                n += 1;
            }
        }
        Ok(n)
    }
}

/// Whether an index `from_addr` (`Name <a@b>` or `a@b`) is this address (lower case).
pub fn sender_is(from_addr: &str, address: &str) -> bool {
    let t = from_addr.trim();
    let a = match (t.rfind('<'), t.rfind('>')) {
        (Some(l), Some(r)) if l < r => &t[l + 1..r],
        _ => t,
    };
    a.trim().eq_ignore_ascii_case(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_document_round_trips_in_exchanges_layout() {
        let list = vec![
            ClassificationOverride { id: [7; 16], other: true, address: "news@shop.example".into(), display_name: "Shop News".into() },
            ClassificationOverride { id: [9; 16], other: false, address: "x@y.example".into(), display_name: "x@y.example".into() },
        ];
        let doc = write_overrides(&list);
        // Version 1 / compatible 1, Int32 count, then GUID, Int32 class, two length-prefixed strings.
        assert_eq!(&doc[..6], &[1, 1, 2, 0, 0, 0]);
        assert_eq!(&doc[6..22], &[7; 16]);
        assert_eq!(&doc[22..26], &[1, 0, 0, 0]);
        assert_eq!(doc[26], 17);
        assert_eq!(read_overrides(&doc), Some(list));
        assert_eq!(read_overrides(&doc[..doc.len() - 1]), None, "a cut document is refused");
        assert_eq!(read_overrides(&[2, 2, 0, 0, 0, 0]), None, "another version is refused");
    }

    #[test]
    fn a_sender_is_an_address_not_a_part_of_one() {
        assert!(sender_is("Ann <Ann@X.example>", "ann@x.example"));
        assert!(sender_is("ann@x.example", "ann@x.example"));
        assert!(!sender_is("Joann <joann@x.example>", "ann@x.example"));
    }
}
