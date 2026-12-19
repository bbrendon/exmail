//! ROP ids (MS-OXCROPS 2.2.2) and request-length parsing for every id.
//!
//! A ROP buffer holds requests back to back without framing, so the server must know the exact length of
//! every request to reach the next one, even for ROPs it answers with an error. [`skip_request`] consumes
//! exactly the bytes of one request (the RopId byte is already consumed) for all ROPs of the protocol.

use crate::props::{PropValue, Style, pt};
use crate::restrict::Restriction;
use crate::wire::{Reader, WireError, WireResult};

pub const RELEASE: u8 = 0x01;
pub const OPEN_FOLDER: u8 = 0x02;
pub const OPEN_MESSAGE: u8 = 0x03;
pub const GET_HIERARCHY_TABLE: u8 = 0x04;
pub const GET_CONTENTS_TABLE: u8 = 0x05;
pub const CREATE_MESSAGE: u8 = 0x06;
pub const GET_PROPERTIES_SPECIFIC: u8 = 0x07;
pub const GET_PROPERTIES_ALL: u8 = 0x08;
pub const GET_PROPERTIES_LIST: u8 = 0x09;
pub const SET_PROPERTIES: u8 = 0x0A;
pub const DELETE_PROPERTIES: u8 = 0x0B;
pub const SAVE_CHANGES_MESSAGE: u8 = 0x0C;
pub const REMOVE_ALL_RECIPIENTS: u8 = 0x0D;
pub const MODIFY_RECIPIENTS: u8 = 0x0E;
pub const READ_RECIPIENTS: u8 = 0x0F;
pub const RELOAD_CACHED_INFORMATION: u8 = 0x10;
pub const SET_MESSAGE_READ_FLAG: u8 = 0x11;
pub const SET_COLUMNS: u8 = 0x12;
pub const SORT_TABLE: u8 = 0x13;
pub const RESTRICT: u8 = 0x14;
pub const QUERY_ROWS: u8 = 0x15;
pub const GET_STATUS: u8 = 0x16;
pub const QUERY_POSITION: u8 = 0x17;
pub const SEEK_ROW: u8 = 0x18;
pub const SEEK_ROW_BOOKMARK: u8 = 0x19;
pub const SEEK_ROW_FRACTIONAL: u8 = 0x1A;
pub const CREATE_BOOKMARK: u8 = 0x1B;
pub const CREATE_FOLDER: u8 = 0x1C;
pub const DELETE_FOLDER: u8 = 0x1D;
pub const DELETE_MESSAGES: u8 = 0x1E;
pub const GET_MESSAGE_STATUS: u8 = 0x1F;
pub const SET_MESSAGE_STATUS: u8 = 0x20;
pub const GET_ATTACHMENT_TABLE: u8 = 0x21;
pub const OPEN_ATTACHMENT: u8 = 0x22;
pub const CREATE_ATTACHMENT: u8 = 0x23;
pub const DELETE_ATTACHMENT: u8 = 0x24;
pub const SAVE_CHANGES_ATTACHMENT: u8 = 0x25;
pub const SET_RECEIVE_FOLDER: u8 = 0x26;
pub const GET_RECEIVE_FOLDER: u8 = 0x27;
pub const REGISTER_NOTIFICATION: u8 = 0x29;
pub const NOTIFY: u8 = 0x2A;
pub const OPEN_STREAM: u8 = 0x2B;
pub const READ_STREAM: u8 = 0x2C;
pub const WRITE_STREAM: u8 = 0x2D;
pub const SEEK_STREAM: u8 = 0x2E;
pub const SET_STREAM_SIZE: u8 = 0x2F;
pub const SET_SEARCH_CRITERIA: u8 = 0x30;
pub const GET_SEARCH_CRITERIA: u8 = 0x31;
pub const SUBMIT_MESSAGE: u8 = 0x32;
pub const MOVE_COPY_MESSAGES: u8 = 0x33;
pub const ABORT_SUBMIT: u8 = 0x34;
pub const MOVE_FOLDER: u8 = 0x35;
pub const COPY_FOLDER: u8 = 0x36;
pub const QUERY_COLUMNS_ALL: u8 = 0x37;
pub const ABORT: u8 = 0x38;
pub const COPY_TO: u8 = 0x39;
pub const COPY_TO_STREAM: u8 = 0x3A;
pub const CLONE_STREAM: u8 = 0x3B;
pub const GET_PERMISSIONS_TABLE: u8 = 0x3E;
pub const GET_RULES_TABLE: u8 = 0x3F;
pub const MODIFY_PERMISSIONS: u8 = 0x40;
pub const MODIFY_RULES: u8 = 0x41;
pub const GET_OWNING_SERVERS: u8 = 0x42;
pub const LONG_TERM_ID_FROM_ID: u8 = 0x43;
pub const ID_FROM_LONG_TERM_ID: u8 = 0x44;
pub const PUBLIC_FOLDER_IS_GHOSTED: u8 = 0x45;
pub const OPEN_EMBEDDED_MESSAGE: u8 = 0x46;
pub const SET_SPOOLER: u8 = 0x47;
pub const SPOOLER_LOCK_MESSAGE: u8 = 0x48;
pub const GET_ADDRESS_TYPES: u8 = 0x49;
pub const TRANSPORT_SEND: u8 = 0x4A;
pub const FAST_TRANSFER_SOURCE_COPY_MESSAGES: u8 = 0x4B;
pub const FAST_TRANSFER_SOURCE_COPY_FOLDER: u8 = 0x4C;
pub const FAST_TRANSFER_SOURCE_COPY_TO: u8 = 0x4D;
pub const FAST_TRANSFER_SOURCE_GET_BUFFER: u8 = 0x4E;
pub const FIND_ROW: u8 = 0x4F;
pub const PROGRESS: u8 = 0x50;
pub const TRANSPORT_NEW_MAIL: u8 = 0x51;
pub const GET_VALID_ATTACHMENTS: u8 = 0x52;
pub const FAST_TRANSFER_DESTINATION_CONFIGURE: u8 = 0x53;
pub const FAST_TRANSFER_DESTINATION_PUT_BUFFER: u8 = 0x54;
pub const GET_NAMES_FROM_PROPERTY_IDS: u8 = 0x55;
pub const GET_PROPERTY_IDS_FROM_NAMES: u8 = 0x56;
pub const UPDATE_DEFERRED_ACTION_MESSAGES: u8 = 0x57;
pub const EMPTY_FOLDER: u8 = 0x58;
pub const EXPAND_ROW: u8 = 0x59;
pub const COLLAPSE_ROW: u8 = 0x5A;
pub const LOCK_REGION_STREAM: u8 = 0x5B;
pub const UNLOCK_REGION_STREAM: u8 = 0x5C;
pub const COMMIT_STREAM: u8 = 0x5D;
pub const GET_STREAM_SIZE: u8 = 0x5E;
pub const QUERY_NAMED_PROPERTIES: u8 = 0x5F;
pub const GET_PER_USER_LONG_TERM_IDS: u8 = 0x60;
pub const GET_PER_USER_GUID: u8 = 0x61;
pub const READ_PER_USER_INFORMATION: u8 = 0x63;
pub const WRITE_PER_USER_INFORMATION: u8 = 0x64;
pub const SET_READ_FLAGS: u8 = 0x66;
pub const COPY_PROPERTIES: u8 = 0x67;
pub const GET_RECEIVE_FOLDER_TABLE: u8 = 0x68;
pub const FAST_TRANSFER_SOURCE_COPY_PROPERTIES: u8 = 0x69;
pub const GET_COLLAPSE_STATE: u8 = 0x6B;
pub const SET_COLLAPSE_STATE: u8 = 0x6C;
pub const SET_TRANSPORT: u8 = 0x6D;
pub const PENDING: u8 = 0x6E;
pub const GET_OPTIONS_DATA: u8 = 0x6F;
pub const SYNCHRONIZATION_CONFIGURE: u8 = 0x70;
pub const SYNCHRONIZATION_IMPORT_MESSAGE_CHANGE: u8 = 0x72;
pub const SYNCHRONIZATION_IMPORT_HIERARCHY_CHANGE: u8 = 0x73;
pub const SYNCHRONIZATION_IMPORT_DELETES: u8 = 0x74;
pub const SYNCHRONIZATION_UPLOAD_STATE_STREAM_BEGIN: u8 = 0x75;
pub const SYNCHRONIZATION_UPLOAD_STATE_STREAM_CONTINUE: u8 = 0x76;
pub const SYNCHRONIZATION_UPLOAD_STATE_STREAM_END: u8 = 0x77;
pub const SYNCHRONIZATION_IMPORT_MESSAGE_MOVE: u8 = 0x78;
pub const SET_PROPERTIES_NO_REPLICATE: u8 = 0x79;
pub const DELETE_PROPERTIES_NO_REPLICATE: u8 = 0x7A;
pub const GET_STORE_STATE: u8 = 0x7B;
pub const GET_EFFECTIVE_RIGHTS: u8 = 0x7C;
pub const GET_ALL_PER_USER_LONG_TERM_IDS: u8 = 0x7D;
pub const SET_MESSAGE_FLAGS: u8 = 0x9A;
pub const WRITE_STREAM_EXTENDED: u8 = 0xA3;
pub const SYNCHRONIZATION_OPEN_COLLECTOR: u8 = 0x7E;
pub const GET_LOCAL_REPLICA_IDS: u8 = 0x7F;
pub const SYNCHRONIZATION_IMPORT_READ_STATE_CHANGES: u8 = 0x80;
pub const RESET_TABLE: u8 = 0x81;
pub const SYNCHRONIZATION_GET_TRANSFER_STATE: u8 = 0x82;
pub const TELL_VERSION: u8 = 0x86;
pub const FREE_BOOKMARK: u8 = 0x89;
pub const WRITE_AND_COMMIT_STREAM: u8 = 0x90;
pub const HARD_DELETE_MESSAGES: u8 = 0x91;
pub const HARD_DELETE_MESSAGES_AND_SUBFOLDERS: u8 = 0x92;
pub const SET_LOCAL_REPLICA_MIDSET_DELETED: u8 = 0x93;
pub const FAST_TRANSFER_DESTINATION_PUT_BUFFER_EXTENDED: u8 = 0x9D;
pub const LOGON: u8 = 0xFE;
pub const BUFFER_TOO_SMALL: u8 = 0xFF;

/// Is `rop` a request id of the protocol (not reserved, not a response-only id)?
pub fn is_known(rop: u8) -> bool {
    matches!(rop, 0x01..=0x27 | 0x29 | 0x2B..=0x3B | 0x3E..=0x61 | 0x63 | 0x64 | 0x66..=0x69 | 0x6B..=0x6D | 0x6F | 0x70 | 0x72..=0x7D | 0x7E..=0x82 | 0x86 | 0x89 | 0x90..=0x93 | 0x9A | 0xA3 | 0xFE)
}

fn tags(r: &mut Reader<'_>, count: usize) -> WireResult<()> {
    r.check_count(count, 4)?;
    r.skip(count * 4)
}

fn ids(r: &mut Reader<'_>, count: usize) -> WireResult<()> {
    r.check_count(count, 8)?;
    r.skip(count * 8)
}

/// Skips `n` TaggedPropertyValues (any type, including restrictions and rule actions).
pub fn skip_tagged_values(r: &mut Reader<'_>, n: usize) -> WireResult<()> {
    r.check_count(n, 4)?;
    for _ in 0..n {
        let tag = crate::props::PropTag(r.u32()?);
        match tag.ptype() {
            pt::SRESTRICTION => {
                Restriction::read(r)?;
            }
            pt::ACTIONS => skip_actions(r)?,
            t => {
                PropValue::read(r, t, Style::Rop)?;
            }
        }
    }
    Ok(())
}

/// RuleAction (MS-OXORULE 2.2.5.1): ActionsCount (2 bytes), then per block `ActionLength (2) + that many bytes`.
fn skip_actions(r: &mut Reader<'_>) -> WireResult<()> {
    let n = r.u16()? as usize;
    r.check_count(n, 3)?;
    for _ in 0..n {
        let len = r.u16()? as usize;
        r.skip(len)?;
    }
    Ok(())
}

fn text(r: &mut Reader<'_>, unicode: bool) -> WireResult<()> {
    if unicode {
        r.utf16z()?;
    } else {
        r.cstr()?;
    }
    Ok(())
}

/// One PropertyName of GetPropertyIdsFromNames; returns bytes consumed through the reader.
fn skip_property_name(r: &mut Reader<'_>) -> WireResult<()> {
    match r.u8()? {
        0x00 => r.skip(16 + 4),
        0x01 => {
            r.skip(16)?;
            let n = r.u8()? as usize;
            r.skip(n)
        }
        0xFF => Ok(()),
        _ => Err(WireError::Invalid("property name kind")),
    }
}

/// Consumes the rest of one ROP request. The RopId byte has been read already.
///
/// Fails for ids that are not requests (`RopNotify`, `RopPending`, reserved ids, `RopBufferTooSmall`).
pub fn skip_request(rop: u8, r: &mut Reader<'_>) -> WireResult<()> {
    let sized = |r: &mut Reader<'_>| -> WireResult<()> {
        let n = r.u16()? as usize;
        r.skip(n)
    };
    match rop {
        // RopId, LogonId, InputHandleIndex only.
        GET_PROPERTIES_LIST | GET_STATUS | QUERY_POSITION | CREATE_BOOKMARK | QUERY_COLUMNS_ALL | ABORT | RESET_TABLE | COMMIT_STREAM | GET_STREAM_SIZE | GET_RECEIVE_FOLDER_TABLE | SET_SPOOLER
        | GET_ADDRESS_TYPES | TRANSPORT_SEND | SET_TRANSPORT | GET_STORE_STATE | SYNCHRONIZATION_UPLOAD_STATE_STREAM_END | RELEASE => r.skip(2),
        // Two handle indexes (or logon + two) and nothing else.
        CREATE_ATTACHMENT | CLONE_STREAM | SYNCHRONIZATION_GET_TRANSFER_STATE => r.skip(3),
        // LogonId, InputHandleIndex, OutputHandleIndex, one flag byte.
        GET_HIERARCHY_TABLE | GET_CONTENTS_TABLE | GET_ATTACHMENT_TABLE | GET_PERMISSIONS_TABLE | GET_RULES_TABLE | SYNCHRONIZATION_OPEN_COLLECTOR => r.skip(4),
        OPEN_FOLDER => r.skip(3 + 8 + 1),
        OPEN_MESSAGE => r.skip(3 + 2 + 8 + 1 + 8),
        CREATE_MESSAGE => r.skip(3 + 2 + 8 + 1),
        GET_PROPERTIES_SPECIFIC => {
            r.skip(2 + 2 + 2)?;
            let n = r.u16()? as usize;
            tags(r, n)
        }
        GET_PROPERTIES_ALL => r.skip(2 + 2 + 2),
        SET_PROPERTIES | SET_PROPERTIES_NO_REPLICATE => {
            r.skip(2)?;
            sized(r)
        }
        DELETE_PROPERTIES | DELETE_PROPERTIES_NO_REPLICATE => {
            r.skip(2)?;
            let n = r.u16()? as usize;
            tags(r, n)
        }
        SAVE_CHANGES_MESSAGE | SET_MESSAGE_READ_FLAG | SAVE_CHANGES_ATTACHMENT => r.skip(4),
        REMOVE_ALL_RECIPIENTS => r.skip(2 + 4),
        MODIFY_RECIPIENTS => {
            r.skip(2)?;
            let cols = r.u16()? as usize;
            tags(r, cols)?;
            let rows = r.u16()? as usize;
            r.check_count(rows, 7)?;
            for _ in 0..rows {
                r.skip(4 + 1)?;
                sized(r)?;
            }
            Ok(())
        }
        READ_RECIPIENTS => r.skip(2 + 4 + 2),
        RELOAD_CACHED_INFORMATION => r.skip(2 + 2),
        SET_COLUMNS => {
            r.skip(2 + 1)?;
            let n = r.u16()? as usize;
            tags(r, n)
        }
        SORT_TABLE => {
            r.skip(2 + 1)?;
            let n = r.u16()? as usize;
            r.skip(4)?;
            r.check_count(n, 5)?;
            r.skip(n * 5)
        }
        RESTRICT => {
            r.skip(2 + 1)?;
            sized(r)
        }
        QUERY_ROWS => r.skip(2 + 1 + 1 + 2),
        SEEK_ROW => r.skip(2 + 1 + 4 + 1),
        SEEK_ROW_BOOKMARK => {
            r.skip(2)?;
            sized(r)?;
            r.skip(4 + 1)
        }
        SEEK_ROW_FRACTIONAL => r.skip(2 + 8),
        FREE_BOOKMARK => {
            r.skip(2)?;
            sized(r)
        }
        FIND_ROW => {
            r.skip(2 + 1)?;
            sized(r)?;
            r.skip(1)?;
            sized(r)
        }
        EXPAND_ROW => r.skip(2 + 2 + 8),
        COLLAPSE_ROW => r.skip(2 + 8),
        GET_COLLAPSE_STATE => r.skip(2 + 8 + 4),
        GET_EFFECTIVE_RIGHTS => {
            r.skip(2)?;
            let n = r.u32()? as usize;
            r.check_count(n, 1)?;
            r.skip(n)?;
            r.skip(8)
        }
        // StoreLongTermId: a GUID, the 6 byte global counter and 2 bytes of padding.
        GET_ALL_PER_USER_LONG_TERM_IDS => r.skip(2 + 24),
        // MessageId, Flags, FlagsMask.
        SET_MESSAGE_FLAGS => r.skip(2 + 8 + 4 + 4),
        WRITE_STREAM_EXTENDED => {
            r.skip(2)?;
            sized(r)
        }
        SET_COLLAPSE_STATE => {
            r.skip(2)?;
            sized(r)
        }
        CREATE_FOLDER => {
            r.skip(3)?;
            let _folder_type = r.u8()?;
            let unicode = r.u8()? != 0;
            r.skip(2)?;
            text(r, unicode)?;
            text(r, unicode)
        }
        DELETE_FOLDER => r.skip(2 + 1 + 8),
        DELETE_MESSAGES | HARD_DELETE_MESSAGES => {
            r.skip(2 + 1 + 1)?;
            let n = r.u16()? as usize;
            ids(r, n)
        }
        SET_READ_FLAGS => {
            r.skip(2 + 1 + 1)?;
            let n = r.u16()? as usize;
            ids(r, n)
        }
        GET_MESSAGE_STATUS => r.skip(2 + 8),
        SET_MESSAGE_STATUS => r.skip(2 + 8 + 4 + 4),
        OPEN_ATTACHMENT => r.skip(3 + 1 + 4),
        DELETE_ATTACHMENT => r.skip(2 + 4),
        SET_RECEIVE_FOLDER => {
            r.skip(2 + 8)?;
            r.cstr().map(|_| ())
        }
        GET_RECEIVE_FOLDER => {
            r.skip(2)?;
            r.cstr().map(|_| ())
        }
        REGISTER_NOTIFICATION => {
            r.skip(3)?;
            let types = r.u16()?;
            if types & 0x0400 != 0 {
                r.skip(1)?;
            }
            if r.u8()? == 0 {
                r.skip(16)?;
            }
            Ok(())
        }
        OPEN_STREAM => r.skip(3 + 4 + 1),
        READ_STREAM => {
            r.skip(2)?;
            if r.u16()? == 0xBABE {
                r.skip(4)?;
            }
            Ok(())
        }
        WRITE_STREAM | WRITE_AND_COMMIT_STREAM | FAST_TRANSFER_DESTINATION_PUT_BUFFER | FAST_TRANSFER_DESTINATION_PUT_BUFFER_EXTENDED => {
            r.skip(2)?;
            sized(r)
        }
        SEEK_STREAM => r.skip(2 + 1 + 8),
        SET_STREAM_SIZE => r.skip(2 + 8),
        COPY_TO_STREAM => r.skip(3 + 8),
        LOCK_REGION_STREAM | UNLOCK_REGION_STREAM => r.skip(2 + 8 + 8 + 4),
        SET_SEARCH_CRITERIA => {
            r.skip(2)?;
            sized(r)?;
            let n = r.u16()? as usize;
            ids(r, n)?;
            r.skip(4)
        }
        GET_SEARCH_CRITERIA => r.skip(2 + 3),
        SUBMIT_MESSAGE => r.skip(2 + 1),
        MOVE_COPY_MESSAGES => {
            r.skip(3)?;
            let n = r.u16()? as usize;
            ids(r, n)?;
            r.skip(2)
        }
        ABORT_SUBMIT => r.skip(2 + 8 + 8),
        MOVE_FOLDER => {
            r.skip(3)?;
            let _async = r.u8()?;
            let unicode = r.u8()? != 0;
            r.skip(8)?;
            text(r, unicode)
        }
        COPY_FOLDER => {
            r.skip(3)?;
            let _async = r.u8()?;
            let _recursive = r.u8()?;
            let unicode = r.u8()? != 0;
            r.skip(8)?;
            text(r, unicode)
        }
        EMPTY_FOLDER | HARD_DELETE_MESSAGES_AND_SUBFOLDERS => r.skip(2 + 1 + 1),
        COPY_TO => {
            r.skip(3 + 3)?;
            let n = r.u16()? as usize;
            tags(r, n)
        }
        COPY_PROPERTIES => {
            r.skip(3 + 2)?;
            let n = r.u16()? as usize;
            tags(r, n)
        }
        MODIFY_PERMISSIONS | MODIFY_RULES => {
            r.skip(2 + 1)?;
            let n = r.u16()? as usize;
            r.check_count(n, 3)?;
            for _ in 0..n {
                r.skip(1)?;
                let values = r.u16()? as usize;
                skip_tagged_values(r, values)?;
            }
            Ok(())
        }
        GET_OWNING_SERVERS | LONG_TERM_ID_FROM_ID | PUBLIC_FOLDER_IS_GHOSTED => r.skip(2 + 8),
        ID_FROM_LONG_TERM_ID | GET_PER_USER_GUID => r.skip(2 + 24),
        GET_PER_USER_LONG_TERM_IDS => r.skip(2 + 16),
        READ_PER_USER_INFORMATION => r.skip(2 + 24 + 1 + 4 + 2),
        WRITE_PER_USER_INFORMATION => {
            r.skip(2 + 24 + 1)?;
            let offset = r.u32()?;
            sized(r)?;
            if offset == 0 {
                r.skip(16)?;
            }
            Ok(())
        }
        OPEN_EMBEDDED_MESSAGE => r.skip(3 + 2 + 1),
        SPOOLER_LOCK_MESSAGE => r.skip(2 + 8 + 1),
        TRANSPORT_NEW_MAIL => {
            r.skip(2 + 8 + 8)?;
            r.cstr()?;
            r.skip(4)
        }
        GET_OPTIONS_DATA => {
            r.skip(2)?;
            r.cstr()?;
            r.skip(1)
        }
        FAST_TRANSFER_SOURCE_COPY_MESSAGES => {
            r.skip(3)?;
            let n = r.u16()? as usize;
            ids(r, n)?;
            r.skip(2)
        }
        FAST_TRANSFER_SOURCE_COPY_FOLDER => r.skip(3 + 2),
        FAST_TRANSFER_SOURCE_COPY_TO => {
            r.skip(3 + 1 + 4 + 1)?;
            let n = r.u16()? as usize;
            tags(r, n)
        }
        FAST_TRANSFER_SOURCE_COPY_PROPERTIES => {
            r.skip(3 + 1 + 1 + 1)?;
            let n = r.u16()? as usize;
            tags(r, n)
        }
        FAST_TRANSFER_SOURCE_GET_BUFFER => {
            r.skip(2)?;
            if r.u16()? == 0xBABE {
                r.skip(2)?;
            }
            Ok(())
        }
        FAST_TRANSFER_DESTINATION_CONFIGURE => r.skip(3 + 2),
        PROGRESS => r.skip(2 + 1),
        GET_VALID_ATTACHMENTS => {
            r.skip(2)?;
            let n = r.u16()? as usize;
            r.check_count(n, 4)?;
            r.skip(n * 4)
        }
        GET_NAMES_FROM_PROPERTY_IDS => {
            r.skip(2)?;
            let n = r.u16()? as usize;
            r.check_count(n, 2)?;
            r.skip(n * 2)
        }
        GET_PROPERTY_IDS_FROM_NAMES => {
            r.skip(2 + 1)?;
            let n = r.u16()? as usize;
            r.check_count(n, 1)?;
            for _ in 0..n {
                skip_property_name(r)?;
            }
            Ok(())
        }
        UPDATE_DEFERRED_ACTION_MESSAGES => {
            r.skip(2)?;
            sized(r)?;
            sized(r)
        }
        QUERY_NAMED_PROPERTIES => {
            r.skip(2 + 1)?;
            if r.u8()? != 0 {
                r.skip(16)?;
            }
            Ok(())
        }
        TELL_VERSION => r.skip(2 + 6),
        SYNCHRONIZATION_CONFIGURE => {
            r.skip(3 + 1 + 1 + 2)?;
            sized(r)?;
            r.skip(4)?;
            let n = r.u16()? as usize;
            tags(r, n)
        }
        SYNCHRONIZATION_IMPORT_MESSAGE_CHANGE => {
            r.skip(3 + 1)?;
            let n = r.u16()? as usize;
            skip_tagged_values(r, n)
        }
        SYNCHRONIZATION_IMPORT_HIERARCHY_CHANGE => {
            r.skip(2)?;
            let h = r.u16()? as usize;
            skip_tagged_values(r, h)?;
            let p = r.u16()? as usize;
            skip_tagged_values(r, p)
        }
        SYNCHRONIZATION_IMPORT_DELETES => {
            r.skip(2 + 1)?;
            let n = r.u16()? as usize;
            skip_tagged_values(r, n)
        }
        SYNCHRONIZATION_UPLOAD_STATE_STREAM_BEGIN => r.skip(2 + 4 + 4),
        SYNCHRONIZATION_UPLOAD_STATE_STREAM_CONTINUE => {
            r.skip(2)?;
            let n = r.u32()? as usize;
            r.skip(n)
        }
        SYNCHRONIZATION_IMPORT_MESSAGE_MOVE => {
            r.skip(2)?;
            for _ in 0..5 {
                let n = r.u32()? as usize;
                r.skip(n)?;
            }
            Ok(())
        }
        SYNCHRONIZATION_IMPORT_READ_STATE_CHANGES => {
            r.skip(2)?;
            sized(r)
        }
        GET_LOCAL_REPLICA_IDS => r.skip(2 + 4),
        SET_LOCAL_REPLICA_MIDSET_DELETED => {
            r.skip(2)?;
            sized(r)
        }
        LOGON => {
            r.skip(2 + 1 + 4 + 4)?;
            sized(r)
        }
        _ => Err(WireError::Unsupported("not a ROP request")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Writer;

    /// A request of every shape, built the way a client would, followed by a sentinel byte that must
    /// be left untouched.
    fn assert_exact(rop: u8, body: &[u8]) {
        let mut buf = body.to_vec();
        buf.push(0xAB);
        let mut r = Reader::new(&buf);
        skip_request(rop, &mut r).unwrap_or_else(|e| panic!("rop {rop:#04x}: {e}"));
        assert_eq!(r.remaining(), 1, "rop {rop:#04x} consumed the wrong number of bytes");
    }

    fn w(f: impl FnOnce(&mut Writer)) -> Vec<u8> {
        let mut w = Writer::new();
        f(&mut w);
        w.into_vec()
    }

    #[test]
    fn every_request_shape_is_consumed_exactly() {
        let tag = |w: &mut Writer, n: usize| {
            for i in 0..n {
                w.u32(0x0037_001F + i as u32);
            }
        };
        assert_exact(RELEASE, &[0, 1]);
        assert_exact(OPEN_FOLDER, &w(|w| {
            w.bytes(&[0, 0, 1]).u64(7).u8(0);
        }));
        assert_exact(OPEN_MESSAGE, &w(|w| {
            w.bytes(&[0, 0, 1]).u16(0x4E4).u64(1).u8(0).u64(2);
        }));
        assert_exact(CREATE_MESSAGE, &w(|w| {
            w.bytes(&[0, 0, 1]).u16(0x4E4).u64(1).u8(0);
        }));
        assert_exact(SET_COLUMNS, &w(|w| {
            w.bytes(&[0, 0, 0]).u16(3);
            tag(w, 3);
        }));
        assert_exact(SORT_TABLE, &w(|w| {
            w.bytes(&[0, 0, 0]).u16(2).u16(0).u16(0).bytes(&[0; 10]);
        }));
        assert_exact(RESTRICT, &w(|w| {
            w.bytes(&[0, 0, 0]).u16(5).bytes(&[8, 1, 2, 3, 4]);
        }));
        assert_exact(QUERY_ROWS, &[0, 0, 0, 1, 50, 0]);
        assert_exact(SEEK_ROW_BOOKMARK, &w(|w| {
            w.bytes(&[0, 0]).u16(4).bytes(&[1, 2, 3, 4]).i32(-1).u8(1);
        }));
        assert_exact(FIND_ROW, &w(|w| {
            w.bytes(&[0, 0, 0]).u16(2).bytes(&[8, 8]).u8(1).u16(1).u8(9);
        }));
        assert_exact(CREATE_FOLDER, &w(|w| {
            w.bytes(&[0, 0, 1, 1, 1, 0, 0]).utf16z("New").utf16z("c");
        }));
        assert_exact(CREATE_FOLDER, &w(|w| {
            w.bytes(&[0, 0, 1, 1, 0, 0, 0]).cstr("New").cstr("");
        }));
        assert_exact(DELETE_MESSAGES, &w(|w| {
            w.bytes(&[0, 0, 0, 0]).u16(2).u64(1).u64(2);
        }));
        assert_exact(MOVE_COPY_MESSAGES, &w(|w| {
            w.bytes(&[0, 0, 1]).u16(1).u64(1).bytes(&[0, 1]);
        }));
        assert_exact(MOVE_FOLDER, &w(|w| {
            w.bytes(&[0, 0, 1, 0, 1]).u64(5).utf16z("x");
        }));
        assert_exact(REGISTER_NOTIFICATION, &w(|w| {
            w.bytes(&[0, 0, 1]).u16(0x7E).u8(1);
        }));
        assert_exact(REGISTER_NOTIFICATION, &w(|w| {
            w.bytes(&[0, 0, 1]).u16(0x7E).u8(0).u64(1).u64(2);
        }));
        assert_exact(READ_STREAM, &w(|w| {
            w.bytes(&[0, 0]).u16(0xBABE).u32(100_000);
        }));
        assert_exact(READ_STREAM, &w(|w| {
            w.bytes(&[0, 0]).u16(100);
        }));
        assert_exact(WRITE_STREAM, &w(|w| {
            w.bytes(&[0, 0]).u16(3).bytes(&[1, 2, 3]);
        }));
        assert_exact(SET_PROPERTIES, &w(|w| {
            w.bytes(&[0, 0]).u16(2 + 4 + 4).u16(1).u32(0x1000_0003).u32(5);
        }));
        assert_exact(SET_PROPERTIES_NO_REPLICATE, &w(|w| {
            w.bytes(&[0, 0]).u16(2).u16(0);
        }));
        assert_exact(GET_PROPERTY_IDS_FROM_NAMES, &w(|w| {
            w.bytes(&[0, 0, 0]).u16(2);
            w.u8(0).guid(&uuid::Uuid::nil()).u32(0x8503);
            w.u8(1).guid(&uuid::Uuid::nil()).u8(6).utf16z("ab");
        }));
        assert_exact(MODIFY_RECIPIENTS, &w(|w| {
            w.bytes(&[0, 0]).u16(1).u32(0x3001_001F).u16(2);
            w.u32(0).u8(1).u16(3).bytes(&[1, 2, 3]);
            w.u32(1).u8(2).u16(0);
        }));
        assert_exact(MODIFY_RULES, &w(|w| {
            // One rule with a restriction value and an action value.
            w.bytes(&[0, 0, 0]).u16(1).u8(1).u16(2);
            w.u32(0x6679_00FD).bytes(&[8, 1, 2, 3, 4]);
            w.u32(0x6680_00FE).u16(1).u16(3).bytes(&[1, 2, 3]);
        }));
        assert_exact(SYNCHRONIZATION_IMPORT_MESSAGE_MOVE, &w(|w| {
            w.bytes(&[0, 0]);
            for n in 0..5u32 {
                w.u32(n).zeros(n as usize);
            }
        }));
        assert_exact(WRITE_PER_USER_INFORMATION, &w(|w| {
            w.bytes(&[0, 0]).zeros(24).u8(1).u32(0).u16(2).bytes(&[1, 2]).zeros(16);
        }));
        assert_exact(GET_EFFECTIVE_RIGHTS, &w(|w| {
            w.bytes(&[0, 0]).u32(3).bytes(&[1, 2, 3]).u64(7);
        }));
        assert_exact(GET_ALL_PER_USER_LONG_TERM_IDS, &w(|w| {
            w.bytes(&[0, 0]).zeros(24);
        }));
        assert_exact(SET_MESSAGE_FLAGS, &w(|w| {
            w.bytes(&[0, 0]).u64(1).u32(0).u32(0);
        }));
        assert_exact(WRITE_STREAM_EXTENDED, &w(|w| {
            w.bytes(&[0, 0]).u16(3).bytes(&[1, 2, 3]);
        }));
        assert_exact(FAST_TRANSFER_SOURCE_COPY_TO, &w(|w| {
            w.bytes(&[0, 0, 0, 0]).u32(0).u8(0).u16(1).u32(5);
        }));
        assert_exact(LOGON, &w(|w| {
            w.bytes(&[0, 0, 1]).u32(0).u32(0).u16(3).bytes(&[b'a', b'b', 0]);
        }));
    }

    #[test]
    fn truncated_and_hostile_requests_fail_cleanly() {
        for rop in 0..=0xFFu8 {
            // Garbage never panics and never reads beyond the buffer.
            for fill in [0x00u8, 0xFF, 0x41] {
                let buf = [fill; 9];
                let mut r = Reader::new(&buf);
                let _ = skip_request(rop, &mut r);
                assert!(r.pos() <= buf.len());
            }
        }
        // A claimed count that does not fit is rejected before any allocation or loop.
        let mut r = Reader::new(&[0, 0, 0, 0xFF, 0xFF]);
        assert!(skip_request(SET_COLUMNS, &mut r).is_err());
        let mut r = Reader::new(&[0, 0, 0xFF, 0xFF]);
        assert!(skip_request(DELETE_MESSAGES, &mut r).is_err());
        for rop in [NOTIFY, PENDING, BUFFER_TOO_SMALL, 0x00, 0x28, 0x3C] {
            assert!(skip_request(rop, &mut Reader::new(&[0; 32])).is_err(), "{rop:#04x}");
            assert!(!is_known(rop));
        }
    }

    #[test]
    fn imported_rop_ids_are_requests() {
        for rop in [GET_EFFECTIVE_RIGHTS, GET_ALL_PER_USER_LONG_TERM_IDS, SET_MESSAGE_FLAGS, WRITE_STREAM_EXTENDED] {
            assert!(is_known(rop), "rop {rop:#04x} must be known");
            let mut r = Reader::new(&[0; 32]);
            assert!(skip_request(rop, &mut r).is_ok(), "rop {rop:#04x} must be skippable");
        }
    }

    #[test]
    fn get_properties_specific_layout() {
        // RopGetPropertiesSpecific is parsed by its handler; the skipper must still be exact.
        let b = w(|w| {
            w.bytes(&[0, 0]).u16(0).u16(1).u16(2).u32(1).u32(2);
        });
        let mut buf = b.clone();
        buf.push(0xAB);
        let mut r = Reader::new(&buf);
        skip_request(GET_PROPERTIES_SPECIFIC, &mut r).unwrap();
        assert_eq!(r.remaining(), 1);
    }
}
