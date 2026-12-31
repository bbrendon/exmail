//! ExportItems and UploadItems: an item as a base64 FastTransfer stream.
//!
//! The `Data` element is a sequence of frames `[FxOpcodes: i32 LE][length: i32 LE][payload]`, base64 encoded as one
//! piece: `Config` (8 bytes, flags and transfer method, which must be 1 = CopyTo), then `TransferBuffer` frames carrying
//! the MS-OXCFXICS message stream (the store's `MapiProp.ExportObject` = CopyTo of the message). exmail makes and reads
//! that stream with its MAPI engine, driven in-process through `ex_mapi::rop::EmsmdbSession` (read-only use of ex-mapi):
//! export = OpenMessage + FastTransferSourceCopyTo + GetBuffer, upload = CreateMessage/OpenMessage +
//! FastTransferDestinationConfigure + PutBuffer + SaveChangesMessage.

use super::items::resolve_any;
use super::{close, message, open, typed_children};
use crate::{
    Ctx,
    access::need,
    error::{EwsError, R},
    render,
    render::resolve_folder,
    xml::{Node, Out},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ex_mapi::{
    ids::{MailboxIdentity, StoreId, fid_for_folder_row, item_from_mid, mid_for_item_row},
    rop::EmsmdbSession,
    ropids as id,
    wire::{Reader, Writer},
};

/// `ExportItems.DocumentIdMarker`: an exported id may carry `<id><marker><DocumentId>`.
const DOCUMENT_ID_MARKER: &str = "4887312c-8b40-4fec-a252-f2749065c0e5";
/// `FxOpcodes`.
const FX_CONFIG: i32 = 1;
const FX_TRANSFER_BUFFER: i32 = 2;
const FX_IS_INTERFACE_OK: i32 = 3;
const FX_TELL_PARTNER_VERSION: i32 = 4;
/// The frame size of an export (`ExportItems.ByteBuffer` is 32 KiB).
const EXPORT_CHUNK: u16 = 0x7000;
/// Largest upload accepted (the same bound as a message through EWS).
const MAX_UPLOAD: usize = 64 * 1024 * 1024;
/// A PutBuffer carries at most this much.
const PUT_CHUNK: usize = 0x4000;

// Handle table slots of the in-process MAPI session.
const H_LOGON: u8 = 0;
const H_MSG: u8 = 2;
const H_FX: u8 = 3;
const H_TABLE: u8 = 4;

const EC_NOT_FOUND: u32 = 0x8004_010F;
const EC_ACCESS_DENIED: u32 = 0x8007_0005;

fn schema_validation() -> EwsError {
    EwsError::msg("ErrorInvalidRequest", "The request failed schema validation.")
}

fn corrupt(culprit: &str) -> EwsError {
    EwsError::msg("ErrorCorruptData", format!("The uploaded item data is corrupt ({culprit})."))
}

fn from_rop(code: u32) -> EwsError {
    match code {
        EC_NOT_FOUND => EwsError::new("ErrorItemNotFound"),
        EC_ACCESS_DENIED => EwsError::new("ErrorAccessDenied"),
        // ecShutoffQuotaExceeded.
        0x0000_04DD => EwsError::new("ErrorQuotaExceeded"),
        _ => corrupt("exception"),
    }
}

/// An in-process MAPI session on one mailbox, logged on.
struct Rops {
    sess: EmsmdbSession,
    ctx: Ctx,
    hs: Vec<u32>,
}

impl Rops {
    async fn open(ctx: &Ctx) -> Result<Self, u32> {
        let a = &ctx.acct;
        let identity = MailboxIdentity::new(a.id, &a.primary_address, &a.display_name, &ctx.state.config.hostname);
        let mut r = Rops { sess: EmsmdbSession::new(identity, 1252), ctx: ctx.clone(), hs: vec![u32::MAX; 8] };
        let mut w = Writer::new();
        // RopLogon: private logon of the own mailbox (empty essdn).
        w.u8(id::LOGON).u8(0).u8(H_LOGON).u8(1).u32(0x0100_0000).u32(0).u16(0);
        r.run(w.as_slice()).await?;
        Ok(r)
    }

    /// Runs one ROP; the response is returned when its ReturnValue is 0.
    async fn run(&mut self, rop: &[u8]) -> Result<Vec<u8>, u32> {
        let out = self.sess.execute(&self.ctx.state, rop, self.hs.clone(), 0x7FF0, false).await;
        self.hs = out.handles;
        let code = out.rops.get(2..6).map_or(0x8000_4005, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        if code != 0 {
            return Err(code);
        }
        Ok(out.rops)
    }

    fn header(rop: u8, in_idx: u8, out_idx: Option<u8>) -> Writer {
        let mut w = Writer::new();
        w.u8(rop).u8(0).u8(in_idx);
        if let Some(o) = out_idx {
            w.u8(o);
        }
        w
    }

    async fn open_message(&mut self, folder: i64, item: i64, mode: u8) -> Result<(), u32> {
        let mut w = Self::header(id::OPEN_MESSAGE, H_LOGON, Some(H_MSG));
        w.u16(0x04E4);
        fid_for_folder_row(folder).write(&mut w);
        w.u8(mode);
        mid_for_item_row(item).write(&mut w);
        self.run(w.as_slice()).await.map(|_| ())
    }

    /// The message as MS-OXCFXICS stream bytes (the CopyTo of an `IMessage`).
    async fn export_stream(&mut self) -> Result<Vec<Vec<u8>>, u32> {
        let mut w = Self::header(id::FAST_TRANSFER_SOURCE_COPY_TO, H_MSG, Some(H_FX));
        // Level 0 (sub-objects too), no flags, Unicode strings; nothing excluded.
        w.u8(0).u32(0).u8(ex_mapi::ics_sync::SEND_UNICODE | ex_mapi::ics_sync::SEND_FORCE_UNICODE).u16(0);
        self.run(w.as_slice()).await?;
        let mut chunks = Vec::new();
        for _ in 0..4096 {
            let mut g = Self::header(id::FAST_TRANSFER_SOURCE_GET_BUFFER, H_FX, None);
            g.u16(EXPORT_CHUNK);
            let rsp = self.run(g.as_slice()).await?;
            let mut r = Reader::new(&rsp[6..]);
            let bad = |_| 0x8000_4005u32;
            let status = r.u16().map_err(bad)?;
            let _in_progress = r.u16().map_err(bad)?;
            let _total = r.u16().map_err(bad)?;
            let _reserved = r.u8().map_err(bad)?;
            let n = r.u16().map_err(bad)? as usize;
            let data = r.bytes(n).map_err(bad)?;
            if !data.is_empty() {
                chunks.push(data.to_vec());
            }
            // TransferStatus: 0 error, 1 partial, 2 no room, 3 done.
            match status {
                3 => return Ok(chunks),
                1 => {}
                _ => return Err(0x8000_4005),
            }
        }
        Err(0x8000_4005)
    }

    /// Empties an opened message like `MapiFxProxyProvider.Clear`: attachments, recipients, then every property.
    async fn clear_message(&mut self) -> Result<(), u32> {
        // Attachments, by number from the attachment table.
        let mut t = Self::header(id::GET_ATTACHMENT_TABLE, H_MSG, Some(H_TABLE));
        t.u8(0);
        self.run(t.as_slice()).await?;
        let mut c = Self::header(id::SET_COLUMNS, H_TABLE, None);
        // PidTagAttachNumber.
        c.u8(0).u16(1).u32(0x0E21_0003);
        self.run(c.as_slice()).await?;
        let mut q = Self::header(id::QUERY_ROWS, H_TABLE, None);
        q.u8(0).u8(1).u16(0x7FFF);
        let rsp = self.run(q.as_slice()).await?;
        let mut r = Reader::new(&rsp[6..]);
        let bad = |_| 0x8000_4005u32;
        let _origin = r.u8().map_err(bad)?;
        let rows = r.u16().map_err(bad)? as usize;
        let mut nums = Vec::new();
        for _ in 0..rows.min(0x7FFF) {
            // A StandardPropertyRow: flag 0, then the value.
            if r.u8().map_err(bad)? == 0 {
                nums.push(r.u32().map_err(bad)?);
            }
        }
        for n in nums {
            let mut d = Self::header(id::DELETE_ATTACHMENT, H_MSG, None);
            d.u32(n);
            self.run(d.as_slice()).await?;
        }
        let mut rr = Self::header(id::REMOVE_ALL_RECIPIENTS, H_MSG, None);
        rr.u32(0);
        self.run(rr.as_slice()).await?;
        // Properties: the list the store reports, minus the identity and bookkeeping ones.
        let list = self.run(Self::header(id::GET_PROPERTIES_LIST, H_MSG, None).as_slice()).await?;
        let mut r = Reader::new(&list[6..]);
        let n = r.u16().map_err(bad)? as usize;
        let mut tags = Vec::new();
        for _ in 0..n {
            let t = r.u32().map_err(bad)?;
            // Creation time, MID/FID/parent FID/change number and the entry id stay (they are not deletable).
            if !matches!((t >> 16) as u16, 0x3007 | 0x674A | 0x6748 | 0x6749 | 0x67A4 | 0x0FFF | 0x0E21) {
                tags.push(t);
            }
        }
        if !tags.is_empty() {
            let mut d = Self::header(id::DELETE_PROPERTIES, H_MSG, None);
            d.u16(tags.len() as u16);
            for t in tags {
                d.u32(t);
            }
            self.run(d.as_slice()).await?;
        }
        Ok(())
    }

    async fn create_message(&mut self, folder: i64, associated: bool) -> Result<(), u32> {
        let mut w = Self::header(id::CREATE_MESSAGE, H_LOGON, Some(H_MSG));
        w.u16(0x04E4);
        fid_for_folder_row(folder).write(&mut w);
        w.u8(u8::from(associated));
        self.run(w.as_slice()).await.map(|_| ())
    }

    /// Feeds the stream into the open message and saves it; returns the item row.
    async fn upload_and_save(&mut self, stream: &[u8]) -> Result<i64, u32> {
        let mut cf = Self::header(id::FAST_TRANSFER_DESTINATION_CONFIGURE, H_MSG, Some(H_FX));
        // CopyTo, no flags.
        cf.u8(1).u8(0);
        self.run(cf.as_slice()).await?;
        for piece in stream.chunks(PUT_CHUNK) {
            let mut pb = Self::header(id::FAST_TRANSFER_DESTINATION_PUT_BUFFER, H_FX, None);
            pb.u16(piece.len() as u16).bytes(piece);
            self.run(pb.as_slice()).await?;
        }
        let mut sv = Writer::new();
        // ResponseHandleIndex 5 (unused slot), input = the message; 0x0C = KeepOpenReadWrite | ForceSave.
        sv.u8(id::SAVE_CHANGES_MESSAGE).u8(0).u8(5).u8(H_MSG).u8(0x0C);
        let rsp = self.run(sv.as_slice()).await?;
        let mut r = Reader::new(&rsp[6..]);
        let bad = |_| 0x8000_4005u32;
        let _in_idx = r.u8().map_err(bad)?;
        let mid = StoreId::read(&mut r).map_err(bad)?;
        // The row-derived id; a message made here never has a client-chosen one.
        item_from_mid(mid).ok_or(0x8000_4005u32)
    }
}

/// `<id><DocumentId marker><n>`: the id and the DocumentId a client appended (`ExportItems.ExportItemsFromRequest`).
fn split_document_id(id: &str) -> &str {
    match id.find(DOCUMENT_ID_MARKER) {
        Some(i) if i > 0 => &id[..i],
        _ => id,
    }
}

pub async fn export_items(ctx: &Ctx, req: &Node) -> R<String> {
    let nodes = typed_children(req.m("ItemIds"));
    if nodes.is_empty() {
        return Err(schema_validation());
    }
    let mut o = Out::new();
    open(&mut o, "ExportItems");
    for n in nodes {
        let r: R<String> = async {
            // An element without an Id attribute is a schema error.
            let raw = n.attr("Id").ok_or_else(schema_validation)?;
            let mut item_node = n.clone();
            for a in &mut item_node.attrs {
                if a.0 == "Id" {
                    a.1 = split_document_id(raw).to_owned();
                }
            }
            let (tctx, it, _) = resolve_any(ctx, &item_node, need::READ).await?;
            let mut rops = Rops::open(&tctx).await.map_err(from_rop)?;
            rops.open_message(it.folder_id, it.id, 0).await.map_err(from_rop)?;
            let chunks = rops.export_stream().await.map_err(from_rop)?;
            let mut blob = Vec::new();
            // The frames `MapiProp.ExportObject` gives the proxy: Config (flags 0, transfer method 1 = CopyTo), then the buffers.
            let mut frame = |op: i32, data: &[u8]| {
                blob.extend_from_slice(&op.to_le_bytes());
                blob.extend_from_slice(&(data.len() as i32).to_le_bytes());
                blob.extend_from_slice(data);
            };
            frame(FX_CONFIG, &[0, 0, 0, 0, 1, 0, 0, 0]);
            for c in &chunks {
                frame(FX_TRANSFER_BUFFER, c);
            }
            let mut x = Out::new();
            render::write_item_id(&tctx, &mut x, "m:ItemId", &it);
            x.el("m:Data", &B64.encode(&blob));
            Ok(x.finish())
        }
        .await;
        message(&mut o, "ExportItemsResponseMessage", r);
    }
    close(&mut o, "ExportItems");
    Ok(o.finish())
}

pub async fn upload_items(ctx: &Ctx, req: &Node) -> R<String> {
    let items = req.m("Items").ok_or_else(schema_validation)?;
    let nodes = typed_children(Some(items));
    // `StepCount` is the node count; an empty list has no steps (the schema requires one).
    let mut o = Out::new();
    open(&mut o, "UploadItems");
    for n in nodes {
        // One save: an uploaded item is created, not also modified (lab).
        let r = ex_store::events::one_save(upload_one(ctx, n)).await;
        message(&mut o, "UploadItemsResponseMessage", r);
    }
    close(&mut o, "UploadItems");
    Ok(o.finish())
}

/// The frames of an upload checked like `UploadItems.UpdateOrCreateItem` and `XsoMessageProxy.ProcessRequest`: the
/// concatenated TransferBuffer payloads.
fn read_frames(data: &[u8]) -> R<Vec<u8>> {
    let mut pos = 0usize;
    let mut configured = false;
    let mut stream = Vec::new();
    while pos < data.len() {
        if pos + 8 > data.len() {
            return Err(corrupt("buffer length"));
        }
        let op = i32::from_le_bytes(data[pos..pos + 4].try_into().expect("4 bytes"));
        let len = i32::from_le_bytes(data[pos + 4..pos + 8].try_into().expect("4 bytes"));
        pos += 8;
        // A negative length would not advance the loop in the original; it is corrupt here.
        if len < 0 || pos + len as usize > data.len() {
            return Err(corrupt("buffer length"));
        }
        let payload = &data[pos..pos + len as usize];
        pos += len as usize;
        match op {
            FX_CONFIG => {
                // XsoMessageProxy.GetFxProcessor: 8 bytes, transfer method (offset 4) 1 = CopyTo.
                if payload.len() != 8 {
                    return Err(corrupt("transfer method length"));
                }
                if u32::from_le_bytes(payload[4..8].try_into().expect("4 bytes")) != 1 {
                    return Err(corrupt("transfer method"));
                }
                configured = true;
                stream.clear();
            }
            FX_TRANSFER_BUFFER => {
                if payload.is_empty() {
                    return Err(corrupt("FxOpcodes.TransferBuffer && request == null"));
                }
                if !configured {
                    return Err(corrupt("opcode out of order"));
                }
                if stream.len() + payload.len() > MAX_UPLOAD {
                    return Err(corrupt("buffer length"));
                }
                stream.extend_from_slice(payload);
            }
            FX_IS_INTERFACE_OK | FX_TELL_PARTNER_VERSION => {}
            _ => return Err(corrupt("unexpected opcode")),
        }
    }
    Ok(stream)
}

async fn upload_one(ctx: &Ctx, n: &Node) -> R<String> {
    let action = n.attr("CreateAction").ok_or_else(schema_validation)?;
    let associated = match n.attr("IsAssociated") {
        None => false,
        Some(v) => crate::xml::parse_bool(v).ok_or_else(|| EwsError::msg("ErrorInvalidValueForProperty", "The value is invalid for property IsAssociated."))?,
    };
    let (try_update, ok_to_create) = match action {
        "CreateNew" => (false, true),
        "Update" => (true, false),
        "UpdateOrCreate" => (true, true),
        _ => return Err(EwsError::msg("ErrorInvalidRequest", "The CreateAction value of an uploaded item is not valid.")),
    };
    // UpdateOrCreateItem: the child nodes by local name; the last of each wins.
    let (mut parent, mut item_id, mut data) = (None, None, None);
    for c in &n.children {
        match c.name.as_str() {
            "ParentFolderId" => parent = Some(c),
            "ItemId" => item_id = Some(c),
            "Data" => data = Some(c),
            _ => {}
        }
    }
    if n.children.is_empty() {
        return Err(EwsError::msg("ErrorInvalidRequest", "An uploaded item must contain child nodes."));
    }
    let parent = parent.ok_or_else(|| EwsError::msg("ErrorInvalidRequest", "An uploaded item must contain a ParentFolderId node."))?;
    let data = data.ok_or_else(|| EwsError::msg("ErrorInvalidRequest", "An uploaded item must contain a Data node."))?;
    // `ParentFolderId` is itself a FolderIdType element (`Id` attribute), converted by `ConvertXmlToIdAndSession`.
    let mut folder_node = parent.clone();
    folder_node.name = "FolderId".to_owned();
    let folder_node = &folder_node;
    let (tctx, folder) = match resolve_folder(ctx, folder_node, need::CREATE).await {
        Ok(f) => f,
        // ObjectNotFoundException -> ErrorParentFolderNotFoundException.
        Err(e) if e.code == "ErrorFolderNotFound" => return Err(EwsError::new("ErrorParentFolderNotFound")),
        Err(e) => return Err(e),
    };
    // TryOpenForOverwrite: the item must exist in the parent folder.
    let mut existing = None;
    if try_update {
        if let Some(idn) = item_id {
            match resolve_any(&tctx, idn, need::EDIT).await {
                Ok((c, it, _)) if c.aid() == tctx.aid() && it.folder_id == folder.id => existing = Some(it),
                Ok(_) => {}
                Err(e) if matches!(e.code, "ErrorItemNotFound" | "ErrorNonExistentMailbox") => {}
                Err(e) => return Err(e),
            }
        }
        if existing.is_none() && !ok_to_create {
            return Err(EwsError::msg("ErrorItemNotFound", "The item to update could not be opened for overwrite."));
        }
    }
    let bytes = super::items::b64_decode(&data.text).ok_or_else(|| corrupt("buffer"))?;
    let stream = read_frames(&bytes)?;
    let mut rops = Rops::open(&tctx).await.map_err(from_rop)?;
    match &existing {
        Some(it) => {
            rops.open_message(folder.id, it.id, 1).await.map_err(from_rop)?;
            rops.clear_message().await.map_err(from_rop)?;
        }
        None => rops.create_message(folder.id, associated).await.map_err(from_rop)?,
    }
    let row = rops.upload_and_save(&stream).await.map_err(from_rop)?;
    let saved = tctx.store().item(tctx.aid(), row).await.map_err(|_| corrupt("versionedId"))?;
    let mut x = Out::new();
    render::write_item_id(&tctx, &mut x, "m:ItemId", &saved);
    Ok(x.finish())
}
