//! ItemId / FolderId / AttachmentId / ChangeKey in Exchange's binary layout (analysis/12-ews.md 3.2).
//!
//! `Id` = base64( 00 | storage type | i16 moniker length | moniker | instruction | i16 StoreId length | StoreId
//! [| u8 count, count x (i16 len, bytes)] ). Storage type 3 uses the mailbox GUID as moniker (ids for requests of
//! Exchange2007_SP1 or later); type 0 uses the primary SMTP address (older requests). The StoreId is a 46-byte
//! MAPI long-term EntryID whose global counter holds our 48-bit store id, so EntryId/HexEntryId ConvertId and a
//! future MAPI front end agree with EWS ids.

use crate::error::{EwsError, R};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Folder,
    Item,
}

/// Per-request identity used to encode and validate ids.
#[derive(Debug, Clone)]
pub struct IdCtx {
    pub guid: Uuid,
    pub address: String,
    /// Request version < Exchange2007_SP1: emit SMTP-address based ids.
    pub smtp_based: bool,
}

#[derive(Debug, Clone)]
pub struct Decoded {
    pub kind: Kind,
    pub id: i64,
    pub attachments: Vec<Vec<u8>>,
    /// GUID of the mailbox the id belongs to.
    pub guid: Uuid,
    /// Start of the occurrence (unix seconds, as the series generates it) when the id names one
    /// occurrence of a recurring series.
    pub occurrence: Option<i64>,
    /// The two spare bytes of the EntryID: the item's generation (see [`stamp_of`]); 0 = not stamped, matches any generation.
    pub stamp: u16,
}

/// Marker of the trailing segment of an occurrence id.
const OCCURRENCE_TAG: &[u8; 4] = b"\xFFOCC";

const MAX_ID_B64: usize = 2800;
const MAPI_FOLDER: u16 = 1;
const MAPI_MESSAGE: u16 = 7;

/// The 46-byte EntryID of an object.
pub fn entry_id(guid: &Uuid, kind: Kind, id: i64) -> Vec<u8> {
    entry_id_stamped(guid, kind, id, 0)
}

/// The generation an item id carries: Exchange gives a moved item a new store entry id (the move creates a new message in the
/// target folder), so the id from before the move stops resolving. exmail keeps one store id across moves; the item's
/// `created_modseq` (set on insert, copy and move) tells the generations apart and rides in the EntryID's two spare bytes.
pub fn stamp_of(created_modseq: i64) -> u16 {
    (created_modseq as u64 & 0xFFFF) as u16
}

pub fn entry_id_stamped(guid: &Uuid, kind: Kind, id: i64, stamp: u16) -> Vec<u8> {
    let mut v = Vec::with_capacity(46);
    v.extend_from_slice(&[0, 0, 0, 0]);
    v.extend_from_slice(guid.as_bytes());
    v.extend_from_slice(&(if kind == Kind::Folder { MAPI_FOLDER } else { MAPI_MESSAGE }).to_le_bytes());
    v.extend_from_slice(guid.as_bytes());
    v.extend_from_slice(&(id as u64).to_be_bytes()[2..]);
    v.extend_from_slice(&stamp.to_be_bytes());
    v
}

/// Parses an EntryID produced by [`entry_id`]: object kind, store id and the mailbox GUID it names.
pub fn parse_entry_id(bytes: &[u8]) -> R<(Kind, i64, Uuid)> {
    parse_entry_id_stamped(bytes).map(|(k, i, g, _)| (k, i, g))
}

pub fn parse_entry_id_stamped(bytes: &[u8]) -> R<(Kind, i64, Uuid, u16)> {
    if bytes.len() != 46 || bytes[..4] != [0, 0, 0, 0] {
        return Err(EwsError::new("ErrorInvalidIdMalformed"));
    }
    let guid = Uuid::from_slice(&bytes[4..20]).map_err(|_| EwsError::new("ErrorInvalidIdMalformed"))?;
    let kind = match u16::from_le_bytes([bytes[20], bytes[21]]) {
        MAPI_FOLDER => Kind::Folder,
        MAPI_MESSAGE => Kind::Item,
        _ => return Err(EwsError::new("ErrorInvalidIdMalformed")),
    };
    let mut c = [0u8; 8];
    c[2..].copy_from_slice(&bytes[38..44]);
    Ok((kind, u64::from_be_bytes(c) as i64, guid, u16::from_be_bytes([bytes[44], bytes[45]])))
}

pub fn encode(ctx: &IdCtx, kind: Kind, id: i64, attachments: &[Vec<u8>]) -> String {
    encode_stamped(ctx, kind, id, 0, attachments)
}

/// The mailbox GUID of the public folder mailbox. Fixed (not derived from its current address), so public folder ids
/// survive renaming the mailbox; ids made with it are public folder ids (`IdStorageType.PublicFolder` for folders).
pub fn public_guid() -> Uuid {
    ex_core::ids::mailbox_guid(ex_store::PUBLIC_ACCOUNT_ADDRESS)
}

impl IdCtx {
    /// The ids name the public folder mailbox.
    pub fn is_public(&self) -> bool {
        self.guid == public_guid()
    }
}

/// Id of a public folder item: `IdStorageType.PublicFolderItem`, the item's store id and the folder's.
pub fn encode_public_item(ctx: &IdCtx, id: i64, stamp: u16, folder: i64) -> String {
    let store = entry_id_stamped(&ctx.guid, Kind::Item, id, stamp);
    let parent = entry_id(&ctx.guid, Kind::Folder, folder);
    let mut b = vec![0u8, STORAGE_PUBLIC_ITEM, 0];
    b.extend_from_slice(&(store.len() as i16).to_le_bytes());
    b.extend_from_slice(&store);
    b.extend_from_slice(&(parent.len() as i16).to_le_bytes());
    b.extend_from_slice(&parent);
    B64.encode(b)
}

const STORAGE_PUBLIC_FOLDER: u8 = 1;
const STORAGE_PUBLIC_ITEM: u8 = 2;

pub fn encode_stamped(ctx: &IdCtx, kind: Kind, id: i64, stamp: u16, attachments: &[Vec<u8>]) -> String {
    let store = entry_id_stamped(&ctx.guid, kind, id, stamp);
    let mut b = vec![0u8];
    if kind == Kind::Folder && ctx.is_public() && attachments.is_empty() {
        b.push(STORAGE_PUBLIC_FOLDER);
        b.extend_from_slice(&(store.len() as i16).to_le_bytes());
        b.extend_from_slice(&store);
        return B64.encode(b);
    }
    if ctx.smtp_based {
        b.push(0);
        let m = ctx.address.as_bytes();
        b.extend_from_slice(&(m.len() as i16).to_le_bytes());
        b.extend_from_slice(m);
    } else {
        b.push(3);
        let m = ctx.guid.hyphenated().to_string();
        b.extend_from_slice(&(m.len() as i16).to_le_bytes());
        b.extend_from_slice(m.as_bytes());
    }
    b.push(0); // IdProcessingInstruction.Normal
    b.extend_from_slice(&(store.len() as i16).to_le_bytes());
    b.extend_from_slice(&store);
    if !attachments.is_empty() {
        b.push(attachments.len().min(255) as u8);
        for a in attachments.iter().take(255) {
            b.extend_from_slice(&(a.len() as i16).to_le_bytes());
            b.extend_from_slice(a);
        }
    }
    B64.encode(b)
}

/// Id of one occurrence of the recurring item `id`, named by the start the series generates.
pub fn encode_occurrence(ctx: &IdCtx, id: i64, stamp: u16, original_start: i64) -> String {
    let mut seg = OCCURRENCE_TAG.to_vec();
    seg.extend_from_slice(&original_start.to_be_bytes());
    encode_stamped(ctx, Kind::Item, id, stamp, &[seg])
}

pub fn encode_folder(ctx: &IdCtx, id: i64) -> String {
    encode(ctx, Kind::Folder, id, &[])
}
/// The id of an item, the one form every source (FindItem, GetItem, sync, notifications, attachments' root ids) must agree on.
pub fn item_id(ctx: &IdCtx, item: &ex_store::Item) -> String {
    if ctx.is_public() {
        return encode_public_item(ctx, item.id, stamp_of(item.created_modseq), item.folder_id);
    }
    encode_stamped(ctx, Kind::Item, item.id, stamp_of(item.created_modseq), &[])
}

pub fn encode_item(ctx: &IdCtx, id: i64) -> String {
    encode(ctx, Kind::Item, id, &[])
}

struct Cur<'a>(&'a [u8]);
impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        if self.0.len() < n {
            return Err(EwsError::new("ErrorInvalidIdMalformed"));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> R<u8> {
        Ok(self.take(1)?[0])
    }
    fn i16(&mut self) -> R<usize> {
        let b = self.take(2)?;
        let v = i16::from_le_bytes([b[0], b[1]]);
        usize::try_from(v).map_err(|_| EwsError::new("ErrorInvalidIdMalformed"))
    }
}

/// Decodes an id. It names its mailbox (the moniker and the EntryID inside both carry it); whether the caller
/// may reach that mailbox is decided by the caller of this function (`access`).
pub fn decode(s: &str) -> R<Decoded> {
    let s = s.trim();
    if s.is_empty() {
        return Err(EwsError::new("ErrorInvalidIdEmpty"));
    }
    if s.len() > MAX_ID_B64 {
        return Err(EwsError::new("ErrorInvalidIdStoreObjectIdTooLong"));
    }
    let raw = B64.decode(s).map_err(|_| EwsError::new("ErrorInvalidIdMalformed"))?;
    let mut c = Cur(&raw);
    if c.u8()? != 0 {
        // RLE-compressed ids are never produced by this server.
        return Err(EwsError::new("ErrorInvalidIdMalformed"));
    }
    let storage = c.u8()?;
    if storage == STORAGE_PUBLIC_FOLDER || storage == STORAGE_PUBLIC_ITEM {
        // Public folder ids carry no moniker; the EntryID names the public folder mailbox.
        if storage == STORAGE_PUBLIC_ITEM {
            c.u8()?;
        }
        let slen = c.i16()?;
        let store = c.take(slen)?;
        let (kind, id, guid, stamp) = parse_entry_id_stamped(store)?;
        if (storage == STORAGE_PUBLIC_FOLDER) != (kind == Kind::Folder) {
            return Err(EwsError::new("ErrorInvalidIdMalformed"));
        }
        if storage == STORAGE_PUBLIC_ITEM {
            let flen = c.i16()?;
            let parent = c.take(flen)?;
            parse_entry_id_stamped(parent)?;
        }
        if !c.0.is_empty() {
            return Err(EwsError::new("ErrorInvalidIdMalformed"));
        }
        return Ok(Decoded { kind, id, attachments: Vec::new(), guid, occurrence: None, stamp });
    }
    let mlen = c.i16()?;
    let moniker = c.take(mlen)?;
    if moniker.is_empty() {
        // Live capture: `AAAAAA==` is "Id is malformed", not an access error.
        return Err(EwsError::new("ErrorInvalidIdMalformed"));
    }
    let moniker_guid = match storage {
        3 => std::str::from_utf8(moniker).ok().and_then(|m| Uuid::parse_str(m).ok()).ok_or_else(|| EwsError::new("ErrorInvalidIdMalformed"))?,
        0 => {
            let a = std::str::from_utf8(moniker).map_err(|_| EwsError::new("ErrorInvalidIdMalformed"))?;
            ex_core::ids::mailbox_guid(a)
        }
        _ => return Err(EwsError::new("ErrorInvalidId")),
    };
    let _instruction = c.u8()?;
    let slen = c.i16()?;
    let store = c.take(slen)?;
    let (kind, id, guid, stamp) = parse_entry_id_stamped(store)?;
    if guid != moniker_guid {
        return Err(EwsError::new("ErrorInvalidIdMalformed"));
    }
    let mut attachments = Vec::new();
    let mut occurrence = None;
    if !c.0.is_empty() {
        let n = c.u8()?;
        for _ in 0..n {
            let l = c.i16()?;
            let seg = c.take(l)?;
            if seg.len() == 12 && seg.starts_with(OCCURRENCE_TAG) {
                occurrence = Some(i64::from_be_bytes(seg[4..12].try_into().map_err(|_| EwsError::new("ErrorInvalidIdMalformed"))?));
            } else {
                attachments.push(seg.to_vec());
            }
        }
        if !c.0.is_empty() {
            return Err(EwsError::new("ErrorInvalidIdMalformed"));
        }
    }
    Ok(Decoded { kind, id, attachments, guid, occurrence, stamp })
}

pub fn decode_folder(s: &str) -> R<Decoded> {
    let d = decode(s)?;
    if d.kind != Kind::Folder {
        return Err(EwsError::new("ErrorInvalidFolderId"));
    }
    Ok(d)
}

pub fn decode_item(s: &str) -> R<Decoded> {
    let d = decode(s)?;
    // Lab: a folder id where an item id is expected is ErrorCannotUseFolderIdForItemId (GetItem).
    if d.kind != Kind::Item {
        return Err(EwsError::new("ErrorCannotUseFolderIdForItemId"));
    }
    Ok(d)
}

// ------------------------------------------------------------------ conversation ids

/// `IdStorageType.ConversationIdStorage`: the id of a conversation (`ConversationId` of `FindConversation`).
const STORAGE_CONVERSATION: u8 = 4;

/// Id of the conversation `conv`: `00 | 04 | i16 length | mailbox GUID text | 00 | i16 16 | 16 bytes`, recorded on the lab server
/// (item `ConversationId` of a message and an appointment); the `00` after the moniker is the `IdProcessingInstruction.None` of
/// `ConversationIdConverter.ConversationIdToEwsId` (the thread form below holds `03` there).
pub fn encode_conversation(ctx: &IdCtx, conv: &[u8; 16]) -> String {
    let m = ctx.guid.hyphenated().to_string();
    let mut b = vec![0u8, STORAGE_CONVERSATION];
    b.extend_from_slice(&(m.len() as i16).to_le_bytes());
    b.extend_from_slice(m.as_bytes());
    b.push(0);
    b.extend_from_slice(&16i16.to_le_bytes());
    b.extend_from_slice(conv);
    B64.encode(b)
}

/// `ConversationThreadId` (`ConversationThreadIdConverter`): `00 | 04 | i16 length | mailbox GUID text | 03 24 00 | i16 16 | 16 bytes |
/// i16 16 | 16 bytes`; for a conversation of one thread both blocks hold the conversation id (recorded on the lab server).
pub fn encode_conversation_thread(ctx: &IdCtx, conv: &[u8; 16]) -> String {
    let m = ctx.guid.hyphenated().to_string();
    let mut b = vec![0u8, STORAGE_CONVERSATION];
    b.extend_from_slice(&(m.len() as i16).to_le_bytes());
    b.extend_from_slice(m.as_bytes());
    b.extend_from_slice(&[0x03, 0x24, 0x00]);
    for _ in 0..2 {
        b.extend_from_slice(&16i16.to_le_bytes());
        b.extend_from_slice(conv);
    }
    B64.encode(b)
}

/// The mailbox and the 16 conversation bytes of a conversation id.
pub fn decode_conversation(s: &str) -> R<(Uuid, [u8; 16])> {
    let s = s.trim();
    if s.is_empty() {
        return Err(EwsError::new("ErrorInvalidIdEmpty"));
    }
    if s.len() > MAX_ID_B64 {
        return Err(EwsError::new("ErrorInvalidIdStoreObjectIdTooLong"));
    }
    let bad = || EwsError::new("ErrorInvalidIdMalformed");
    let raw = B64.decode(s).map_err(|_| bad())?;
    let mut c = Cur(&raw);
    if c.u8()? != 0 || c.u8()? != STORAGE_CONVERSATION {
        return Err(bad());
    }
    let mlen = c.i16()?;
    let moniker = c.take(mlen)?;
    let guid = std::str::from_utf8(moniker).ok().and_then(|m| Uuid::parse_str(m).ok()).ok_or_else(bad)?;
    // The processing instruction byte (`00`); ids made before it was written lack it.
    if c.0.len() == 19 && c.0[0] == 0 {
        c.u8()?;
    }
    let n = c.i16()?;
    let bytes: [u8; 16] = c.take(n)?.try_into().map_err(|_| bad())?;
    if !c.0.is_empty() {
        return Err(bad());
    }
    Ok((guid, bytes))
}

// ------------------------------------------------------------------ person ids

/// The 16 `PersonId` bytes of the contact item `id`: its store id (8 bytes) and 8 bytes of a name-based UUID over the mailbox
/// and the id, so that a persona id that was not made here does not name an item by accident.
pub fn person_of_item(guid: &Uuid, id: i64) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&(id as u64).to_be_bytes());
    let mut name = b"exmail-person".to_vec();
    name.extend_from_slice(&(id as u64).to_be_bytes());
    out[8..].copy_from_slice(&Uuid::new_v5(guid, &name).as_bytes()[..8]);
    out
}

/// The item id inside a `PersonId` made by [`person_of_item`], `None` when the check bytes do not fit.
pub fn item_of_person(guid: &Uuid, person: &[u8; 16]) -> Option<i64> {
    let id = i64::from_be_bytes(person[..8].try_into().ok()?);
    (id > 0 && person_of_item(guid, id) == *person).then_some(id)
}

// ------------------------------------------------------------------ change keys

const TYPE_UNKNOWN: i32 = 0;
const TYPE_FOLDER: i32 = 1;
const TYPE_MESSAGE: i32 = 9;
const TYPE_CALENDAR_ITEM: i32 = 15;
const TYPE_CALENDAR_ITEM_OCCURRENCE: i32 = 16;
const TYPE_TASK: i32 = 19;

/// The `StoreObjectType` of an item class. A class Exchange has no type for (`Unknown`) is written as a message.
// Lab: `IPM.Note.Reminder` answers Message, not ReminderMessage.
fn object_type(class: &str) -> i32 {
    let class = class.to_ascii_uppercase();
    match class.as_str() {
        "IPM.NOTE.RULES.OOFTEMPLATE.MICROSOFT" => return 31,
        "IPM.NOTE.RULES.EXTERNALOOFTEMPLATE.MICROSOFT" => return 32,
        "IPM.SHARING" => return 28,
        _ => {}
    }
    const TYPES: &[(&str, i32)] = &[
        ("IPM.NOTE", TYPE_MESSAGE),
        ("IPM.POST", 22),
        ("REPORT", 23),
        ("IPM.APPOINTMENT", TYPE_CALENDAR_ITEM),
        ("IPM.SCHEDULE.MEETING.REQUEST", 11),
        ("IPM.SCHEDULE.MEETING.RESP", 12),
        ("IPM.SCHEDULE.MEETING.CANCELED", 13),
        ("IPM.SCHEDULE.MEETING.NOTIFICATION.FORWARD", 24),
        ("IPM.SCHEDULE.INQUIRY", 30),
        ("IPM.CONTACT.PLACE", 33),
        ("IPM.CONTACT", 17),
        ("IPM.DISTLIST", 18),
        ("IPM.TASK", TYPE_TASK),
        ("IPM.TASKREQUEST", 20),
    ];
    // The class itself or one derived from it (`base.`).
    TYPES.iter().find(|(base, _)| class.strip_prefix(base).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))).map_or(TYPE_MESSAGE, |(_, t)| *t)
}

/// ChangeKey for an object last modified at `modseq`: type, length, then 16-byte GUID + 6-byte counter (an XID).
/// For an item whose class is at hand use [`item_change_key`].
pub fn change_key(guid: &Uuid, kind: Kind, modseq: i64) -> String {
    typed_change_key(guid, if kind == Kind::Folder { TYPE_FOLDER } else { TYPE_MESSAGE }, modseq)
}

/// ChangeKey of an item: its type comes from the item class (an occurrence counts as a calendar item).
pub fn item_change_key(guid: &Uuid, item: &ex_store::Item) -> String {
    typed_change_key(guid, object_type(&item.item_class), item.modseq)
}

/// ChangeKey of an object known by its id only (a deletion in a sync answer, a notification event): just the type. An
/// item's type is not known then, which Exchange2007_SP1 and later write as a message.
// ConcatenatedIdAndChangeKeyFactory.GetConcatenatedId -> ItemUtils.BuildEWSChangeKeyString(null, type). Lab: `CQAAAA==`
// (`AAAAAA==` for Exchange2007), folders `AQAAAA==`.
pub fn bare_change_key(ctx: &IdCtx, kind: Kind) -> String {
    let t = match kind {
        Kind::Folder => TYPE_FOLDER,
        // The id form of Exchange2007 (before SP1).
        _ if ctx.smtp_based => TYPE_UNKNOWN,
        _ => TYPE_MESSAGE,
    };
    B64.encode(t.to_le_bytes())
}

/// Whether the type in the ChangeKey of an item lets a DeleteItem request handle it in a batch: not an unknown type, a
/// calendar item, an occurrence or a task.
pub fn can_be_bulk_deleted(change_key: &str) -> bool {
    let Some(t) = B64.decode(change_key.trim()).ok().and_then(|b| b.first_chunk::<4>().map(|t| i32::from_le_bytes(*t))) else { return false };
    !matches!(t, TYPE_UNKNOWN | TYPE_CALENDAR_ITEM | TYPE_CALENDAR_ITEM_OCCURRENCE | TYPE_TASK)
}

fn typed_change_key(guid: &Uuid, object_type: i32, modseq: i64) -> String {
    let mut b = Vec::with_capacity(30);
    b.extend_from_slice(&object_type.to_le_bytes());
    b.extend_from_slice(&22i32.to_le_bytes());
    b.extend_from_slice(guid.as_bytes());
    b.extend_from_slice(&(modseq as u64).to_be_bytes()[2..]);
    B64.encode(b)
}

/// The modseq inside a ChangeKey from [`change_key`].
pub fn parse_change_key(s: &str, guid: &Uuid) -> R<i64> {
    let b = B64.decode(s.trim()).map_err(|_| EwsError::new("ErrorInvalidChangeKey"))?;
    if b.len() < 4 || b.len() > 512 {
        return Err(EwsError::new("ErrorInvalidChangeKey"));
    }
    if b.len() == 4 {
        return Ok(-1);
    }
    if b.len() < 8 {
        return Err(EwsError::new("ErrorInvalidChangeKey"));
    }
    let len = i32::from_le_bytes(b[4..8].try_into().unwrap_or([0; 4]));
    if len != 22 || b.len() != 8 + 22 {
        return Err(EwsError::new("ErrorInvalidChangeKey"));
    }
    if b[8..24] != guid.as_bytes()[..] {
        return Ok(-1);
    }
    let mut c = [0u8; 8];
    c[2..].copy_from_slice(&b[24..30]);
    Ok(u64::from_be_bytes(c) as i64)
}

// ------------------------------------------------------------------ sync state cookies

/// Opaque SyncState: versioned, checksummed, bound to a kind (items / hierarchy) and a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncState {
    pub hierarchy: bool,
    pub folder_id: i64,
    pub modseq: i64,
    /// Items: highest IMAP uid already reported as created. Hierarchy: highest folder id reported.
    pub watermark: i64,
    /// The first (paged) sync has not finished yet.
    pub initial: bool,
}

const STATE_MAGIC: &[u8; 3] = b"EXS";
const STATE_VERSION: u8 = 1;

impl SyncState {
    pub fn encode(&self) -> String {
        let mut b = Vec::with_capacity(40);
        b.extend_from_slice(STATE_MAGIC);
        b.push(STATE_VERSION);
        b.push(u8::from(self.hierarchy) | (u8::from(self.initial) << 1));
        b.extend_from_slice(&self.folder_id.to_le_bytes());
        b.extend_from_slice(&self.modseq.to_le_bytes());
        b.extend_from_slice(&self.watermark.to_le_bytes());
        let sum = checksum(&b);
        b.extend_from_slice(&sum.to_le_bytes());
        B64.encode(b)
    }

    pub fn decode(s: &str) -> R<Self> {
        let bad = || EwsError::new("ErrorInvalidSyncStateData");
        let b = B64.decode(s.trim()).map_err(|_| bad())?;
        if b.len() != 3 + 1 + 1 + 24 + 4 || &b[..3] != STATE_MAGIC || b[3] != STATE_VERSION {
            return Err(bad());
        }
        let (body, sum) = b.split_at(b.len() - 4);
        if checksum(body).to_le_bytes() != sum {
            return Err(bad());
        }
        let i = |o: usize| i64::from_le_bytes(body[o..o + 8].try_into().unwrap_or([0; 8]));
        Ok(Self {
            hierarchy: body[4] & 1 != 0,
            initial: body[4] & 2 != 0,
            folder_id: i(5),
            modseq: i(13),
            watermark: i(21),
        })
    }
}

fn checksum(b: &[u8]) -> u32 {
    // FNV-1a: detects accidental corruption, not tampering (the state only names data the user may read anyway).
    b.iter().fold(0x811c_9dc5u32, |h, &x| (h ^ u32::from(x)).wrapping_mul(0x0100_0193))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> IdCtx {
        IdCtx { guid: ex_core::ids::mailbox_guid("bob@example.com"), address: "bob@example.com".into(), smtp_based: false }
    }

    #[test]
    fn roundtrip_and_prefix() {
        let c = ctx();
        let id = encode_item(&c, 12345);
        assert!(id.starts_with("AAMk"), "{id}");
        let d = decode(&id).unwrap();
        assert_eq!((d.kind, d.id, d.guid), (Kind::Item, 12345, c.guid));
        let mut c2 = c.clone();
        c2.smtp_based = true;
        let legacy = encode_folder(&c2, 7);
        assert!(legacy.starts_with("AAA") && !legacy.starts_with("AAMk"), "{legacy}");
        assert_eq!(decode(&legacy).unwrap().id, 7);
    }

    #[test]
    fn foreign_and_malformed() {
        let other = IdCtx { guid: ex_core::ids::mailbox_guid("eve@example.com"), address: "eve@example.com".into(), smtp_based: false };
        // A foreign id decodes (the mailbox it names is resolved and access-checked by the caller).
        let d = decode(&encode_item(&other, 1)).unwrap();
        assert_eq!(d.guid, other.guid);
        assert_eq!(decode("!!!").unwrap_err().code, "ErrorInvalidIdMalformed");
        assert_eq!(decode("").unwrap_err().code, "ErrorInvalidIdEmpty");
        assert_eq!(decode("AAMk").unwrap_err().code, "ErrorInvalidIdMalformed");
    }

    #[test]
    fn change_key_tracks_modseq() {
        let g = ctx().guid;
        let a = change_key(&g, Kind::Item, 5);
        assert_ne!(a, change_key(&g, Kind::Item, 6));
        assert_eq!(parse_change_key(&a, &g).unwrap(), 5);
    }

    #[test]
    fn change_key_types() {
        // Lab: the type in the ChangeKey of items of these classes.
        for (class, t) in [
            ("IPM.Note", 9), ("IPM.Note.SMIME", 9), ("IPM.StickyNote", 9), ("IPM.ZZ", 9), ("", 9), ("REPORT.IPM.Note.NDR", 23),
            ("IPM.Schedule.Meeting.Request", 11), ("IPM.Schedule.Meeting.Resp.Pos", 12), ("IPM.Schedule.Meeting.Canceled", 13),
            ("IPM.TaskRequest.Accept", 20), ("IPM.Sharing", 28), ("IPM.Note.Rules.OofTemplate.Microsoft", 31), ("ipm.contact", 17),
            ("IPM.DistList", 18), ("IPM.Task", 19), ("IPM.Appointment", 15), ("IPM.Post.RSS", 22),
        ] {
            assert_eq!(object_type(class), t, "{class}");
        }
        assert!(can_be_bulk_deleted("CQAAAA=="));
        for bad in ["", "AAAAAA==", "DwAAAA==", "EAAAAA==", "EwAAAA==", "CQ==", "?"] {
            assert!(!can_be_bulk_deleted(bad), "{bad}");
        }
    }

    #[test]
    fn sync_state_roundtrip() {
        let s = SyncState { hierarchy: false, folder_id: 3, modseq: 99, watermark: 4, initial: true };
        assert_eq!(SyncState::decode(&s.encode()).unwrap(), s);
        assert!(SyncState::decode("AAAA").is_err());
    }
}
