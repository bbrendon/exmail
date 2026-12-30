//! Property and stream ROPs (MS-OXCPRPT) for the logon, folder, message and attachment objects.

use crate::env::Env;
use crate::mimeview::Att;
use crate::objects::{MAX_STREAM, Obj, StreamObj};
use crate::props::{Cell, PropTag, PropValue, Style, decode_string8, ec, pt, write_row};
use crate::pv::{self, PropMap};
use crate::rop::{EC_ACCESS_DENIED, EC_ERROR, EC_NO_SUPPORT, EC_NOT_FOUND, EC_NULL_OBJECT, EC_TOO_BIG, EmsmdbSession, fail, ok, store_property, store_usage_property};
use crate::rop_msg::{msg_get, msg_tags};
use crate::ropids as id;
use crate::view::{self, FolderView};
use crate::wire::{Reader, WireResult, Writer};
use ex_store::NamedPropKey;
use uuid::Uuid;

/// Most properties one request may set, delete or ask for.
const MAX_PROPS: usize = 8192;
/// Most names one GetPropertyIdsFromNames may resolve.
const MAX_NAMES: usize = 2048;

/// What a property ROP operates on.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Target {
    Logon,
    Folder(i64),
    Message(u32),
    /// Message handle and attachment number.
    Attach(u32, u32),
}

/// Ids that are computed and never stored (a client setting them is told "ok" and ignored).
pub(crate) fn is_computed(id: u16) -> bool {
    matches!(
        id,
        0x0FFF | 0x674A | 0x6749 | 0x6748 | 0x0E05 | 0x0E09 | 0x0FF9 | 0x0FF6 | 0x0FFE | 0x0E08 | 0x0E06 | 0x3007 | 0x3008 | 0x670A | 0x6709 | 0x65E0 | 0x65E1 | 0x65E2 | 0x65E3 | 0x67A4 | 0x0FF4 | 0x0FF7
            | 0x3013 | 0x67AA | 0x0E1B | 0x0E04 | 0x0E03 | 0x0E02 | 0x0E1F | 0x1016 | 0x007D | 0x0057 | 0x0058 | 0x0059 | 0x0026 | 0x3FDE | 0x3FFD
    )
}

/// Properties the server never returns from GetProps: the client computes them. A folder has no PidTagInstanceKey either.
pub(crate) fn client_side(t: Target, id: u16) -> bool {
    match t {
        Target::Folder(_) => matches!(id, 0x0FF7 | 0x0FFE | 0x340D | 0x0FF8 | 0x3900 | 0x0FFF | 0x0FF9 | 0x300B | 0x3414 | 0x6644 | 0x6645 | 0x0FFB | 0x0FFA | 0x663D | 0x0FF6),
        Target::Message(_) => matches!(id, 0x0FFE | 0x340D | 0x0FF8 | 0x3414 | 0x0FFB | 0x0FFA | 0x6670 | 0x0FFF | 0x0FF9 | 0x0FF6 | 0x0E09 | 0x6644 | 0x6645),
        Target::Attach(..) => matches!(id, 0x0FFE | 0x0FF8 | 0x0FF6),
        Target::Logon => false,
    }
}

/// The body format a message stores (`NativeBodyInfo`): the other formats are produced on demand through a stream.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Native {
    Undefined,
    Plain,
    Rtf,
    Html,
}

const BODY_TEXT: u16 = 0x1000;
const BODY_RTF: u16 = 0x1009;
const BODY_HTML: u16 = 0x1013;
const RTF_IN_SYNC: u16 = 0x0E1F;

fn is_body_id(id: u16) -> bool {
    matches!(id, BODY_TEXT | BODY_RTF | BODY_HTML)
}

/// A body the message does not store natively is never returned by GetProps: with a single body property in the request it is
/// ecNotEnoughMemory (the client reads it through a stream, which converts); with several, a missing one is ecNotFound,
/// except the RTF of an HTML message and the plain text of an RTF message (ecNotEnoughMemory). PidTagRtfInSync is computed.
fn fixup_body(tags: &[PropTag], cells: &mut [Cell], native: Native) {
    let exists = native != Native::Undefined;
    let body: Vec<usize> = (0..tags.len()).filter(|i| is_body_id(tags[*i].id())).collect();
    let in_sync = |c: &mut [Cell], f: &dyn Fn(usize) -> bool| {
        for (i, g) in tags.iter().enumerate() {
            if g.id() == RTF_IN_SYNC {
                c[i] = Cell::Value(PropValue::Bool(f(i)));
            }
        }
    };
    let enomem = Cell::Error(ec::OUT_OF_MEMORY);
    if body.len() == 1 {
        if !exists {
            return;
        }
        let i = body[0];
        let is_native = matches!((native, tags[i].id()), (Native::Plain, BODY_TEXT) | (Native::Rtf, BODY_RTF) | (Native::Html, BODY_HTML));
        if !is_native {
            cells[i] = enomem;
        }
        let rtf = tags[i].id() == BODY_RTF;
        in_sync(cells, &|_| if rtf { true } else { native == Native::Rtf });
    } else if native == Native::Html
        && tags.iter().any(|g| g.id() == BODY_TEXT)
        && tags.iter().any(|g| g.id() == BODY_RTF)
        && !tags.iter().any(|g| g.id() == BODY_HTML)
    {
        // Only plain text and RTF asked for, and the message is HTML: both need a conversion.
        if !exists {
            return;
        }
        for (i, g) in tags.iter().enumerate() {
            match g.id() {
                RTF_IN_SYNC => cells[i] = Cell::Value(PropValue::Bool(true)),
                BODY_TEXT | BODY_RTF => cells[i] = Cell::Error(ec::OUT_OF_MEMORY),
                _ => {}
            }
        }
    } else {
        for (i, g) in tags.iter().enumerate() {
            let missing = matches!(cells[i], Cell::Error(EC_NOT_FOUND));
            match g.id() {
                BODY_TEXT if missing && native == Native::Rtf => cells[i] = enomem_cell(),
                BODY_RTF if missing && native == Native::Html => cells[i] = enomem_cell(),
                RTF_IN_SYNC => cells[i] = Cell::Value(PropValue::Bool(native == Native::Rtf)),
                _ => {}
            }
        }
    }
}

fn enomem_cell() -> Cell {
    Cell::Error(ec::OUT_OF_MEMORY)
}

/// A value too big to travel
/// in a property row is ecNotEnoughMemory and has to be read through a stream. The message body (the `NativeBody` column) and
/// attachment data (`Content`) are `legacyTruncationLogic` columns whose limit is one LV chunk of the database
/// (`OptimalStreamChunkSize / 10`): measured on the lab, 8150 bytes for text (4075 characters) and attachment data, 8080 for
/// HTML. Any other string is too big above 65536 bytes (`PropertyBagLargeValueThreshold`), any other binary from 65535
/// (`RcaTypeHelpers`); the room of the response bounds those earlier (`fit_values`).
fn too_big_for_row(target: Target, id: u16, v: &PropValue) -> bool {
    const LARGE: usize = 65536;
    let legacy = match (target, id) {
        (Target::Message(_), BODY_TEXT | BODY_RTF) | (Target::Attach(..), 0x3701) => Some(8150),
        (Target::Message(_), BODY_HTML) => Some(8080),
        _ => None,
    };
    match v {
        PropValue::Unicode(s) => {
            let n = s.encode_utf16().count() * 2;
            n > legacy.unwrap_or(LARGE)
        }
        PropValue::Str8(b) => b.len() * 2 > legacy.unwrap_or(LARGE),
        PropValue::Binary(b) => b.len() > legacy.unwrap_or(LARGE - 2),
        _ => false,
    }
}

/// The size `PropertyRow.RemoveLargestValue` ranks a value by: binary length, 8-bit characters, Unicode characters * 2
/// (everything else, multi-values included, counts 0).
fn rank_size(c: &Cell) -> usize {
    match c {
        Cell::Value(PropValue::Binary(b)) => b.len(),
        Cell::Value(PropValue::Str8(b)) => b.len(),
        Cell::Value(PropValue::Unicode(s)) => s.encode_utf16().count() * 2,
        _ => 0,
    }
}

/// Values smaller than this are never dropped to make a response fit.
const MIN_DROPPED: usize = 255;

/// The stream limit
/// the client sends is not used at all; what bounds the response is the room left in the ROP output buffer. While the
/// serialized result does not fit, the largest string or binary value (at least 255 bytes) becomes ecNotEnoughMemory, and
/// when it was one of the body properties and the plain text, HTML and RTF bodies are all requested, the others that
/// hold a value become ecNotEnoughMemory too (`PropertyRow.RemoveLargestValue`). With nothing left to drop the factory
/// throws BufferOutOfMemoryException (RopBufferTooSmall for the client): the caller sees `false`.
fn fit_values(tags: &[PropTag], vals: &mut [Cell], size_of: impl Fn(&[Cell]) -> usize, room: usize) -> bool {
    loop {
        if size_of(vals) <= room {
            return true;
        }
        let mut largest = (0usize, None::<usize>);
        let (mut html, mut rtf, mut text) = (None, None, None);
        for (i, v) in vals.iter().enumerate() {
            match tags[i].id() {
                0x1013 => html = Some(i),
                0x1009 => rtf = Some(i),
                0x1000 => text = Some(i),
                _ => {}
            }
            let n = rank_size(v);
            if n > largest.0 {
                largest = (n, Some(i));
            }
        }
        let Some(at) = largest.1.filter(|_| largest.0 >= MIN_DROPPED) else { return false };
        vals[at] = Cell::Error(ec::OUT_OF_MEMORY);
        if matches!(tags[at].id(), 0x1013 | 0x1009 | 0x1000)
            && let (Some(h), Some(r), Some(t)) = (html, rtf, text)
        {
            for i in [h, r, t] {
                if !matches!(vals[i], Cell::Error(_)) {
                    vals[i] = Cell::Error(ec::OUT_OF_MEMORY);
                }
            }
        }
    }
}

/// The bytes of a property as a stream shows them.
pub(crate) fn stream_bytes(v: &PropValue) -> Option<Vec<u8>> {
    match v {
        PropValue::Unicode(s) => Some(s.encode_utf16().flat_map(u16::to_le_bytes).collect()),
        PropValue::Str8(b) | PropValue::Binary(b) => Some(b.clone()),
        _ => None,
    }
}

fn value_from_stream(tag: PropTag, buf: &[u8], cpid: u32) -> Option<PropValue> {
    match tag.ptype() {
        pt::UNICODE => {
            let units: Vec<u16> = buf.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            Some(PropValue::Unicode(String::from_utf16_lossy(&units)))
        }
        pt::STRING8 => Some(PropValue::Unicode(decode_string8(buf, cpid))),
        pt::BINARY => Some(PropValue::Binary(buf.to_vec())),
        _ => None,
    }
}

/// Normalises a client-supplied value for storage: 8-bit strings become Unicode.
pub(crate) fn normalise(v: PropValue, cpid: u32) -> PropValue {
    match v {
        PropValue::Str8(b) => PropValue::Unicode(decode_string8(&b, cpid)),
        PropValue::MvStr8(l) => PropValue::MvUnicode(l.iter().map(|b| decode_string8(b, cpid)).collect()),
        other => other,
    }
}

/// Applies a property to an attachment (properties that map to the attachment's own fields).
pub(crate) fn apply_att_prop(a: &mut Att, extra: &mut PropMap, id: u16, v: Option<PropValue>) {
    let text = |v: &Option<PropValue>| v.as_ref().and_then(|v| v.as_str()).map(str::to_owned);
    match id {
        0x3701 => match v {
            Some(PropValue::Binary(b)) => a.data = b,
            _ => a.data.clear(),
        },
        0x3707 | 0x3704 | 0x3001 => {
            // The long file name wins over the 8.3 name and the display name.
            if let Some(n) = text(&v) {
                if id != 0x3704 || a.name.is_empty() {
                    a.name = n;
                }
            } else if id == 0x3707 {
                a.name.clear();
            }
        }
        0x370E => a.content_type = text(&v).unwrap_or_default(),
        0x3712 => a.content_id = text(&v).filter(|s| !s.is_empty()),
        0x3713 => a.content_location = text(&v).filter(|s| !s.is_empty()),
        0x7FFE => a.inline = matches!(v, Some(PropValue::Bool(true))),
        0x3705 => a.is_message = matches!(v, Some(PropValue::I32(5))),
        // Computed from the content.
        0x0E21 | 0x0E20 | 0x0FFE | 0x3703 => {}
        _ => match v {
            Some(v) => {
                extra.insert(id, v);
            }
            None => {
                extra.remove(&id);
            }
        },
    }
}

fn write_problems(w: &mut Writer, problems: &[(usize, PropTag, u32)]) {
    w.u16(problems.len() as u16);
    for (i, t, code) in problems {
        w.u16(*i as u16).u32(t.0).u32(*code);
    }
}

impl EmsmdbSession {
    pub(crate) fn target_at(&self, hs: &[u32], idx: u8) -> Option<(u32, Target)> {
        let h = self.handle_at(hs, idx)?;
        Some((
            h,
            match self.objects.get(&h)? {
                Obj::Logon { .. } => Target::Logon,
                Obj::Folder(f) => Target::Folder(f.id),
                Obj::Message(_) => Target::Message(h),
                Obj::Attachment(a) => Target::Attach(a.msg, a.num),
                _ => return None,
            },
        ))
    }

    /// Folder property access needs ReadProperty (WriteProperty to change); the root folder is exempt for
    /// reads (`AccessCheckOperation.PropertyGet`). Messages are checked when they are opened and saved.
    pub(crate) fn prop_allowed(&self, env: &Env, t: Target, write: bool) -> bool {
        match t {
            Target::Folder(id) if write => env.folder_allows(id, crate::rights::sd::WRITE_PROPERTY, true),
            Target::Folder(id) => env.folders.role(ex_store::FolderRole::Root) == Some(id) || env.folder_allows(id, crate::rights::sd::READ_PROPERTY, true),
            _ => true,
        }
    }

    /// Values of `tags` on a target (`None` = not found).
    pub(crate) async fn read_values(&mut self, env: &Env, t: Target, tags: &[PropTag]) -> Vec<Option<PropValue>> {
        match t {
            Target::Logon => {
                let mut out = Vec::with_capacity(tags.len());
                for g in tags {
                    out.push(match crate::rop::store_usage_property(env, *g).await {
                        Some(v) => Some(v),
                        None => match store_property(&env.identity, env.cpid, *g) {
                            Cell::Value(v) => Some(v),
                            _ => None,
                        },
                    });
                }
                out
            }
            Target::Folder(id) => {
                let Some(f) = env.folders.get(id).cloned() else { return vec![None; tags.len()] };
                let ov = env.store().folder_overlay(env.account(), id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
                let mut view = FolderView::new(f, ov);
                let mut out = Vec::with_capacity(tags.len());
                for g in tags {
                    out.push(view.get(env, *g).await);
                }
                out
            }
            Target::Message(h) => {
                let Some(Obj::Message(mut m)) = self.objects.remove(&h) else { return vec![None; tags.len()] };
                let mut out = Vec::with_capacity(tags.len());
                for g in tags {
                    out.push(msg_get(env, &mut m, *g).await);
                }
                self.objects.insert(h, Obj::Message(m));
                out
            }
            Target::Attach(h, num) => {
                let Some(Obj::Message(m)) = self.objects.get(&h) else { return vec![None; tags.len()] };
                let Some((n, a, extra)) = m.atts.iter().find(|(n, _, _)| *n == num) else { return vec![None; tags.len()] };
                tags.iter().map(|g| view::attach_prop(*n, a, extra, *g, env.cpid)).collect()
            }
        }
    }

    pub(crate) async fn all_tags(&mut self, env: &Env, t: Target) -> Vec<PropTag> {
        match t {
            Target::Logon => {
                let mut out: Vec<PropTag> = [0x3001u16, 0x0FFE, 0x0FFB, 0x661B, 0x661C, 0x6619, 0x340E, 0x340D, 0x66A1, 0x66C3]
                .iter()
                .filter_map(|id| {
                    let tag = PropTag::new(*id, crate::props::pt::UNSPECIFIED);
                    match store_property(&env.identity, env.cpid, tag) {
                        Cell::Value(v) => Some(PropTag::new(*id, v.ptype())),
                        _ => None,
                    }
                })
                .collect();
                for id in [0x666D, 0x682D] {
                    if let Some(v) = store_usage_property(env, PropTag::new(id, crate::props::pt::UNSPECIFIED)).await {
                        out.push(PropTag::new(id, v.ptype()));
                    }
                }
                out
            }
            Target::Folder(id) => {
                let Some(f) = env.folders.get(id).cloned() else { return Vec::new() };
                let ov = env.store().folder_overlay(env.account(), id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
                FolderView::new(f, ov).tags(env).await
            }
            Target::Message(h) => {
                let Some(Obj::Message(mut m)) = self.objects.remove(&h) else { return Vec::new() };
                let v = msg_tags(env, &mut m).await;
                self.objects.insert(h, Obj::Message(m));
                v
            }
            Target::Attach(h, num) => {
                let mut v = view::attach_all_tags();
                if let Some(Obj::Message(m)) = self.objects.get(&h)
                    && let Some((_, a, extra)) = m.atts.iter().find(|(n, _, _)| *n == num)
                {
                    if crate::pim::is_exception_attachment(a) {
                        return view::exception_attach_tags(extra);
                    }
                    if !a.is_message {
                        v.push(PropTag::new(0x3701, pt::BINARY));
                    }
                    for (id, val) in extra {
                        v.push(PropTag::new(*id, val.ptype()));
                    }
                }
                v
            }
        }
    }

    pub(crate) async fn dispatch_prop(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        match rop {
            id::GET_PROPERTIES_SPECIFIC => self.rop_get_specific(env, r, hs, w).await,
            id::GET_PROPERTIES_ALL => self.rop_get_all(env, r, hs, w).await,
            id::GET_PROPERTIES_LIST => self.rop_get_list(env, r, hs, w).await,
            id::SET_PROPERTIES | id::SET_PROPERTIES_NO_REPLICATE => self.rop_set_props(env, rop, r, hs, w).await,
            id::DELETE_PROPERTIES | id::DELETE_PROPERTIES_NO_REPLICATE => self.rop_delete_props(env, rop, r, hs, w).await,
            id::GET_PROPERTY_IDS_FROM_NAMES => self.rop_ids_from_names(env, r, hs, w).await,
            id::GET_NAMES_FROM_PROPERTY_IDS => self.rop_names_from_ids(env, r, hs, w),
            id::QUERY_NAMED_PROPERTIES => self.rop_query_named(env, r, hs, w),
            id::COPY_TO | id::COPY_PROPERTIES => self.rop_copy_props(env, rop, r, hs, w).await,
            id::OPEN_STREAM => self.rop_open_stream(env, r, hs, w).await,
            id::READ_STREAM => self.rop_read_stream(r, hs, w),
            id::WRITE_STREAM | id::WRITE_AND_COMMIT_STREAM | id::WRITE_STREAM_EXTENDED => self.rop_write_stream(rop, r, hs, w),
            id::SEEK_STREAM => self.rop_seek_stream(r, hs, w),
            id::SET_STREAM_SIZE => self.rop_set_stream_size(r, hs, w),
            id::GET_STREAM_SIZE => self.rop_get_stream_size(r, hs, w),
            id::COMMIT_STREAM => self.rop_commit_stream(r, hs, w),
            id::CLONE_STREAM => self.rop_clone_stream(r, hs, w),
            id::LOCK_REGION_STREAM | id::UNLOCK_REGION_STREAM => {
                let _logon = r.u8()?;
                let idx = r.u8()?;
                r.skip(8 + 8 + 4)?;
                if matches!(self.handle_at(hs, idx).and_then(|h| self.objects.get(&h)), Some(Obj::Stream(_))) {
                    // RopNotImplemented, which answers ErrorCode.NotImplemented (0x80040FFF) whatever the stream.
                    fail(w, rop, idx, ec::NOT_IMPLEMENTED);
                } else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                }
                Ok(())
            }
            id::COPY_TO_STREAM => {
                let _logon = r.u8()?;
                let src_idx = r.u8()?;
                let dst_idx = r.u8()?;
                let _bytes = r.u64()?;
                if self.handle_at(hs, src_idx).is_none() {
                    fail(w, rop, src_idx, EC_NULL_OBJECT);
                } else if self.handle_at(hs, dst_idx).is_none() {
                    crate::rop::fail_dst_null(w, rop, src_idx, dst_idx);
                } else {
                    fail(w, rop, src_idx, EC_NO_SUPPORT);
                }
                Ok(())
            }
            _ => self.rop_not_supported(rop, r, hs, w),
        }
    }

    // ---- reading properties ---------------------------------------------------------------------------------

    /// What GetProps shows for the values read: client-side properties are absent, a message shows only the body it stores,
    /// values too big for a row are ecNotEnoughMemory, the body fix-up applies.
    async fn shape_values(&mut self, env: &Env, target: Target, tags: &[PropTag], vals: Vec<Option<PropValue>>) -> Vec<Cell> {
        let native = match target {
            Target::Message(h) => match self.objects.remove(&h) {
                Some(Obj::Message(mut m)) => {
                    let n = crate::rop_msg::native_body(env, &mut m).await;
                    self.objects.insert(h, Obj::Message(m));
                    Some(n)
                }
                Some(o) => {
                    self.objects.insert(h, o);
                    None
                }
                None => None,
            },
            _ => None,
        };
        let mut cells: Vec<Cell> = vals
            .into_iter()
            .zip(tags)
            .map(|(v, g)| {
                let id = g.id();
                let v = if client_side(target, id) { None } else { v };
                let v = match (native, id) {
                    (Some(n), BODY_TEXT) if n != Native::Plain => None,
                    (Some(n), BODY_HTML) if n != Native::Html => None,
                    (Some(n), BODY_RTF) if n != Native::Rtf => None,
                    _ => v,
                };
                match v {
                    Some(v) if too_big_for_row(target, id, &v) => Cell::Error(ec::OUT_OF_MEMORY),
                    Some(v) => Cell::Value(v),
                    None => Cell::Error(EC_NOT_FOUND),
                }
            })
            .collect();
        if let Some(n) = native {
            fixup_body(tags, &mut cells, n);
        }
        cells
    }

    async fn rop_get_specific(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let limit = r.u16()? as usize;
        let want_unicode = r.u16()? != 0;
        let n = r.u16()? as usize;
        r.check_count(n, 4)?;
        let mut tags = Vec::with_capacity(n.min(MAX_PROPS));
        for _ in 0..n {
            tags.push(PropTag(r.u32()?));
        }
        let rop = id::GET_PROPERTIES_SPECIFIC;
        let Some((_, target)) = self.target_at(hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if tags.is_empty() {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        if !self.prop_allowed(env, target, false) {
            fail(w, rop, idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        if n > MAX_PROPS {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        let vals = self.read_values(env, target, &tags).await;
        let mut cells = self.shape_values(env, target, &tags, vals).await;
        // The Unicode flag only decides the type of a PtypUnspecified tag; a
        // PtypString tag is answered as PtypString whatever the flag says (the lab does the same).
        for (c, t) in cells.iter_mut().zip(&tags) {
            if let Cell::Value(PropValue::Unicode(s)) = c
                && !want_unicode
                && t.ptype() == pt::UNSPECIFIED
            {
                *c = Cell::Value(PropValue::Str8(crate::props::encode_string8(s, env.cpid)));
            }
        }
        let _ = limit; // the stream limit is not used (see `fit_values`)
        let room = self.room_after(r);
        let size_of = |c: &[Cell]| {
            let mut t = Writer::new();
            ok(&mut t, rop, idx);
            write_row(&mut t, &tags, c, Style::Rop);
            t.len()
        };
        // Nothing left to drop: BufferOutOfMemoryException, the driver answers RopBufferTooSmall (`execute` does it when the
        // response is longer than the room).
        let _ = fit_values(&tags, &mut cells, size_of, room);
        ok(w, rop, idx);
        write_row(w, &tags, &cells, Style::Rop);
        Ok(())
    }

    async fn rop_get_all(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let limit = r.u16()? as usize;
        let want_unicode = r.u16()? != 0;
        let rop = id::GET_PROPERTIES_ALL;
        let Some((_, target)) = self.target_at(hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if !self.prop_allowed(env, target, false) {
            fail(w, rop, idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        let mut tags = self.all_tags(env, target).await;
        tags.retain(|g| !client_side(target, g.id()));
        let vals = self.read_values(env, target, &tags).await;
        let _ = limit; // the stream limit is not used (see `fit_values`)
        let mut cells = self.shape_values(env, target, &tags, vals.clone()).await;
        let mut present: Vec<PropTag> = Vec::new();
        let mut shown: Vec<Cell> = Vec::new();
        for ((t, v), c) in tags.iter().zip(&vals).zip(cells.drain(..)) {
            // A property with no value is not listed (the all-properties list holds what is stored); computed ones such as
            // PidTagRtfInSync are.
            let body = matches!(target, Target::Message(_)) && is_body_id(t.id());
            if v.is_none() && !matches!(c, Cell::Value(_)) && !body {
                continue;
            }
            if present.len() == usize::from(u16::MAX) {
                break;
            }
            present.push(*t);
            shown.push(match c {
                Cell::Value(PropValue::Unicode(s)) if !want_unicode => Cell::Value(PropValue::Str8(crate::props::encode_string8(&s, env.cpid))),
                c => c,
            });
        }
        let mut cells = shown;
        let encode = |c: &[Cell]| {
            let mut body = Writer::new();
            for (t, c) in present.iter().zip(c) {
                match c {
                    Cell::Value(v) => v.write_tagged(&mut body, t.id(), Style::Rop),
                    Cell::Error(e) => PropValue::Error(*e).write_tagged(&mut body, t.id(), Style::Rop),
                    Cell::NoValue => PropValue::Null.write_tagged(&mut body, t.id(), Style::Rop),
                }
            }
            let mut t = Writer::new();
            ok(&mut t, rop, idx);
            t.u16(c.len() as u16).bytes(body.as_slice());
            t
        };
        let room = self.room_after(r);
        let _ = fit_values(&present, &mut cells, |c| encode(c).len(), room);
        w.bytes(encode(&cells).as_slice());
        Ok(())
    }

    async fn rop_get_list(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let rop = id::GET_PROPERTIES_LIST;
        let Some((_, target)) = self.target_at(hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if !self.prop_allowed(env, target, false) {
            fail(w, rop, idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        let mut tags = self.all_tags(env, target).await;
        tags.retain(|g| !client_side(target, g.id()));
        tags.truncate(u16::MAX as usize);
        ok(w, rop, idx);
        crate::props::write_tag_array16(w, &tags);
        Ok(())
    }

    // ---- writing properties ---------------------------------------------------------------------------------

    /// Outlook creates the four folders (Exchange never does:
    /// `DefaultFoldersCatalog`, `FolderNoCreator`) and writes their entry ids here; they then are the default folders
    /// ([`ex_store::Store::register_sync_issue_folders`]).
    async fn register_sync_issue_folders(&mut self, env: &Env, target: i64, list: &[Vec<u8>]) {
        let is_ren_holder = env.folders.get(target).is_some_and(|f| matches!(f.role(), Some(ex_store::FolderRole::Root | ex_store::FolderRole::Inbox)));
        if !is_ren_holder {
            return;
        }
        let mut found: Vec<(&str, i64)> = Vec::new();
        for (key, idx) in [("conflicts", 0usize), ("syncissues", 1), ("localfailures", 2), ("serverfailures", 3)] {
            let Some(entry) = list.get(idx) else { continue };
            if let Some(row) = folder_row_of_entry_id(env, entry).await {
                found.push((key, row));
            }
        }
        if !found.is_empty() && env.store().register_sync_issue_folders(env.account(), &found).await.unwrap_or(false) {
            self.folders_dirty = true;
        }
    }

    /// Applies values to a target. Returns the problems (index, tag, error).
    pub(crate) async fn write_props(&mut self, env: &Env, t: Target, set: Vec<(PropTag, PropValue)>, delete: Vec<PropTag>) -> Vec<(usize, PropTag, u32)> {
        let mut problems = Vec::new();
        match t {
            Target::Logon => {
                for (i, (tag, _)) in set.iter().enumerate() {
                    problems.push((i, *tag, EC_ACCESS_DENIED));
                }
                for (i, tag) in delete.iter().enumerate() {
                    problems.push((i, *tag, EC_ACCESS_DENIED));
                }
            }
            Target::Folder(id) => {
                let mut blobs = Vec::new();
                let mut ren_entry_ids: Option<Vec<Vec<u8>>> = None;
                // A client cannot set or delete a public folder's limits.
                let Ok(refused) = env.store().client_refused_folder_props(env.account()).await else {
                    problems.push((0, PropTag(0), ec::GENERAL_FAILURE));
                    return problems;
                };
                for (i, (tag, v)) in set.into_iter().enumerate() {
                    if refused.contains(&tag.id()) {
                        problems.push((i, tag, EC_ACCESS_DENIED));
                        continue;
                    }
                    let v = normalise(v, env.cpid);
                    match tag.id() {
                        0x3001 => {
                            let Some(name) = v.as_str().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) else {
                                problems.push((i, tag, ec::INVALID_PARAMETER));
                                continue;
                            };
                            match env.store().update_folder(env.account(), id, Some(&name), None).await {
                                Ok(_) => self.folders_dirty = true,
                                Err(ex_store::Error::Conflict(_)) => problems.push((i, tag, crate::rop::EC_DUPLICATE_NAME)),
                                Err(_) => problems.push((i, tag, EC_ACCESS_DENIED)),
                            }
                        }
                        0x3613 => {
                            if let Some(c) = v.as_str() {
                                if env.store().set_folder_class(env.account(), id, c).await.is_ok() {
                                    self.folders_dirty = true;
                                } else {
                                    problems.push((i, tag, EC_ACCESS_DENIED));
                                }
                            }
                        }
                        x if is_computed(x) => {}
                        x => {
                            if x == 0x36D8 && let PropValue::MvBinary(list) = &v {
                                ren_entry_ids = Some(list.clone());
                            }
                            blobs.push(pv::to_blob(x, &v));
                        }
                    }
                }
                for (i, tag) in delete.iter().enumerate().filter(|(_, t)| refused.contains(&t.id())) {
                    problems.push((i, *tag, EC_ACCESS_DENIED));
                }
                let del: Vec<u16> =
                    delete.iter().map(|t| t.id()).filter(|x| !is_computed(*x) && !refused.contains(x)).collect();
                if (!blobs.is_empty() || !del.is_empty()) && env.store().set_folder_overlay(env.account(), id, &blobs, &del).await.is_err() {
                    problems.push((0, PropTag(0), ec::GENERAL_FAILURE));
                } else if let Some(list) = ren_entry_ids {
                    self.register_sync_issue_folders(env, id, &list).await;
                }
            }
            Target::Message(h) => {
                let Some(Obj::Message(m)) = self.objects.get_mut(&h) else { return problems };
                for (i, (tag, v)) in set.into_iter().enumerate() {
                    if m.read_only {
                        problems.push((i, tag, EC_ACCESS_DENIED));
                        continue;
                    }
                    if tag.id() == 0x3013 {
                        problems.push((i, tag, EC_ACCESS_DENIED));
                        continue;
                    }
                    let v = normalise(v, env.cpid);
                    if tag.id() == 0x001A
                        && let Some(c) = v.as_str()
                    {
                        m.class = c.to_owned();
                    }
                    m.deleted.retain(|d| *d != tag.id());
                    m.pending.insert(tag.id(), v);
                }
                for tag in delete {
                    if !m.read_only {
                        m.pending.remove(&tag.id());
                        if !m.deleted.contains(&tag.id()) {
                            m.deleted.push(tag.id());
                        }
                    }
                }
            }
            Target::Attach(h, num) => {
                let Some(Obj::Message(m)) = self.objects.get_mut(&h) else { return problems };
                let read_only = m.read_only;
                let Some(entry) = m.atts.iter_mut().find(|(n, _, _)| *n == num) else { return problems };
                if read_only {
                    for (i, (tag, _)) in set.iter().enumerate() {
                        problems.push((i, *tag, EC_ACCESS_DENIED));
                    }
                } else {
                    for (tag, v) in set {
                        apply_att_prop(&mut entry.1, &mut entry.2, tag.id(), Some(normalise(v, env.cpid)));
                    }
                    for tag in delete {
                        apply_att_prop(&mut entry.1, &mut entry.2, tag.id(), None);
                    }
                    m.atts_dirty = true;
                }
            }
        }
        problems
    }

    async fn rop_set_props(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let size = r.u16()? as usize;
        let mut body = r.sub(size)?;
        let n = body.u16()? as usize;
        // A TaggedPropertyValue is at least its 4-byte tag (PtypNull); a boolean one is 5 bytes.
        body.check_count(n, 4)?;
        let mut set = Vec::with_capacity(n.min(MAX_PROPS));
        for _ in 0..n {
            let (tag, v) = PropValue::read_tagged(&mut body, Style::Rop)?;
            set.push((tag, v));
        }
        let Some((_, target)) = self.target_at(hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if let Target::Message(h) = target
            && matches!(self.objects.get(&h), Some(Obj::Message(m)) if m.ro_mode)
        {
            fail(w, rop, idx, EC_ERROR);
            return Ok(());
        }
        if !self.prop_allowed(env, target, true) {
            fail(w, rop, idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        if n > MAX_PROPS {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        let problems = self.write_props(env, target, set, Vec::new()).await;
        ok(w, rop, idx);
        write_problems(w, &problems);
        Ok(())
    }

    async fn rop_delete_props(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let n = r.u16()? as usize;
        r.check_count(n, 4)?;
        let mut tags = Vec::with_capacity(n.min(MAX_PROPS));
        for _ in 0..n {
            tags.push(PropTag(r.u32()?));
        }
        let Some((_, target)) = self.target_at(hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if let Target::Message(h) = target
            && matches!(self.objects.get(&h), Some(Obj::Message(m)) if m.ro_mode)
        {
            fail(w, rop, idx, EC_ERROR);
            return Ok(());
        }
        if !self.prop_allowed(env, target, true) {
            fail(w, rop, idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        let problems = self.write_props(env, target, Vec::new(), tags).await;
        ok(w, rop, idx);
        write_problems(w, &problems);
        Ok(())
    }

    // ---- named properties -----------------------------------------------------------------------------------

    async fn rop_ids_from_names(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let flags = r.u8()?;
        let n = r.u16()? as usize;
        r.check_count(n, 1)?;
        let mut keys: Vec<Option<NamedPropKey>> = Vec::with_capacity(n.min(MAX_NAMES));
        for _ in 0..n {
            keys.push(read_property_name(r)?);
        }
        let rop = id::GET_PROPERTY_IDS_FROM_NAMES;
        if self.handle_at(hs, idx).is_none() {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        if n > MAX_NAMES {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        let create = flags & 0x02 != 0;
        let real: Vec<NamedPropKey> = keys.iter().flatten().cloned().collect();
        if !create && real.iter().any(|k| self.named.id_of_key(k).is_none() && crate::named::definition(k).is_some()) {
            crate::pim::ensure_folder_names(env, &real).await;
        }
        // The map is updated in place, so ids created here resolve for the ROPs that follow in this request.
        let ids = self.named.ids_for(env.store(), env.account(), &real, create).await;
        let mut it = ids.into_iter();
        ok(w, rop, idx);
        w.u16(keys.len() as u16);
        for k in &keys {
            let id = match k {
                Some(_) => it.next().flatten().unwrap_or(0),
                None => 0,
            };
            w.u16(id);
        }
        Ok(())
    }

    fn rop_names_from_ids(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let n = r.u16()? as usize;
        r.check_count(n, 2)?;
        let mut ids = Vec::with_capacity(n.min(MAX_NAMES));
        for _ in 0..n {
            ids.push(r.u16()?);
        }
        let rop = id::GET_NAMES_FROM_PROPERTY_IDS;
        if self.handle_at(hs, idx).is_none() {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        ok(w, rop, idx);
        w.u16(ids.len().min(u16::MAX as usize) as u16);
        for id in ids {
            write_property_name(w, env.named.key_of(id).as_ref());
        }
        Ok(())
    }

    fn rop_query_named(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let _flags = r.u8()?;
        let guid = if r.u8()? != 0 { Some(r.guid()?) } else { None };
        let rop = id::QUERY_NAMED_PROPERTIES;
        if self.handle_at(hs, idx).is_none() {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        let all: Vec<(u16, NamedPropKey)> = env
            .named
            .all()
            .into_iter()
            .filter(|(_, k)| guid.is_none_or(|g| match k {
                NamedPropKey::Lid { guid, .. } | NamedPropKey::Name { guid, .. } => *guid == g,
            }))
            .take(4096)
            .collect();
        ok(w, rop, idx);
        w.u16(all.len() as u16);
        for (id, _) in &all {
            w.u16(*id);
        }
        for (_, k) in &all {
            write_property_name(w, Some(k));
        }
        Ok(())
    }

    // ---- CopyTo, CopyProperties -------------------------------------------------------------------------------

    /// RopCopyTo (0x39) and RopCopyProperties (0x67).
    async fn rop_copy_props(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let src_idx = r.u8()?;
        let dst_idx = r.u8()?;
        let _async = r.u8()?;
        let sub_objects = if rop == id::COPY_TO { r.u8()? != 0 } else { false };
        let copy_flags = r.u8()?;
        let n = r.u16()? as usize;
        r.check_count(n, 4)?;
        let mut listed = Vec::with_capacity(n.min(MAX_PROPS));
        for _ in 0..n {
            listed.push(PropTag(r.u32()?));
        }
        let Some((_, src)) = self.target_at(hs, src_idx) else {
            fail(w, rop, src_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let Some((_, dst)) = self.target_at(hs, dst_idx) else {
            crate::rop::fail_dst_null(w, rop, src_idx, dst_idx);
            return Ok(());
        };
        const MOVE: u8 = 0x01;
        const NO_REPLACE: u8 = 0x02;
        if copy_flags & !(MOVE | NO_REPLACE) != 0 {
            fail(w, rop, src_idx, EC_NO_SUPPORT);
            return Ok(());
        }
        // Only message to message, attachment to attachment and folder to folder copies exist; CopyProperties does not
        // move the properties of a folder.
        let supported = matches!((src, dst), (Target::Message(_), Target::Message(_)) | (Target::Attach(..), Target::Attach(..)) | (Target::Folder(_), Target::Folder(_)));
        if !supported || (rop == id::COPY_PROPERTIES && copy_flags & MOVE != 0 && matches!(src, Target::Folder(_))) {
            fail(w, rop, src_idx, EC_NO_SUPPORT);
            return Ok(());
        }
        if let (Target::Message(s), Target::Message(d)) = (src, dst) {
            let same_item = |a: u32, b: u32| match (self.objects.get(&a), self.objects.get(&b)) {
                (Some(Obj::Message(x)), Some(Obj::Message(y))) => matches!((&x.item, &y.item), (Some(a), Some(b)) if a.item.id == b.item.id),
                _ => false,
            };
            if s == d || same_item(s, d) {
                fail(w, rop, src_idx, EC_ACCESS_DENIED);
                return Ok(());
            }
        }
        if !self.prop_allowed(env, dst, true) {
            fail(w, rop, src_idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        let no_replace = copy_flags & NO_REPLACE != 0;
        let excluded: Vec<u16> = if rop == id::COPY_TO { listed.iter().map(|t| t.id()).collect() } else { Vec::new() };
        let mut tags: Vec<PropTag> = if rop == id::COPY_TO { self.all_tags(env, src).await.into_iter().filter(|t| !excluded.contains(&t.id())).collect() } else { listed };
        // 0x0E12 PidTagMessageRecipients and 0x0E13 PidTagMessageAttachments are sub-objects, never copied as properties.
        tags.retain(|t| !is_computed(t.id()) && !matches!(t.id(), 0x0FF6 | 0x0E12 | 0x0E13));
        if no_replace {
            let have = self.read_values(env, dst, &tags).await;
            let mut keep = have.iter();
            tags.retain(|_| keep.next().is_some_and(|v| v.is_none()));
        }
        let vals = self.read_values(env, src, &tags).await;
        let mut copied = Vec::new();
        let mut set = Vec::new();
        for (t, v) in tags.into_iter().zip(vals) {
            if let Some(v) = v {
                copied.push(t);
                set.push((t, v));
            }
        }
        let problems = self.write_props(env, dst, set, Vec::new()).await;
        if copy_flags & MOVE != 0 && problems.is_empty() && !copied.is_empty() && self.prop_allowed(env, src, true) {
            self.write_props(env, src, Vec::new(), copied).await;
        }
        // CopyTo with sub-objects: recipients and attachments of a message, unless excluded.
        if sub_objects && let (Target::Message(s), Target::Message(d)) = (src, dst) {
            let (recips, atts) = match self.objects.get(&s) {
                Some(Obj::Message(m)) => (
                    if excluded.contains(&0x0E12) { None } else { Some(m.recips.clone()) },
                    if excluded.contains(&0x0E13) { None } else { Some(m.atts.clone()) },
                ),
                _ => (None, None),
            };
            if let Some(Obj::Message(m)) = self.objects.get_mut(&d) {
                if let Some(rc) = recips {
                    m.recips = rc;
                    m.recips_dirty = true;
                }
                if let Some(at) = atts {
                    m.next_attach = at.iter().map(|(n, _, _)| n + 1).max().unwrap_or(0).max(m.next_attach);
                    m.atts = at;
                    m.atts_dirty = true;
                }
            }
        }
        ok(w, rop, src_idx);
        write_problems(w, &problems);
        Ok(())
    }

    // ---- streams --------------------------------------------------------------------------------------------

    async fn rop_open_stream(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let tag = PropTag(r.u32()?);
        let mode = r.u8()?;
        let rop = id::OPEN_STREAM;
        let Some((h, target)) = self.target_at(hs, in_idx) else {
            // Exchange (RopHandlerBase.OpenStream): a server object that is not a property bag (a stream, table,
            // notification, ICS context) is ecNotSupported; only a missing handle is a null object.
            let exists = self.handle_at(hs, in_idx).is_some_and(|h| self.objects.contains_key(&h));
            fail(w, rop, out_idx, if exists { EC_NO_SUPPORT } else { EC_NULL_OBJECT });
            return Ok(());
        };
        // Exchange (RopHandler.OpenStream), checked before the property is looked at: OpenSoftDeleted (0x04) only with
        // Create or ReadWrite (else ecAccessDenied); modes other than ReadOnly, ReadWrite, Create and BestAccess are
        // ecNotSupported; and a folder streams Binary properties only (ecNotSupported, as the type was sent).
        let soft = mode & 0x04 != 0;
        let mode = mode & !0x04;
        if soft && mode != 1 && mode != 2 {
            fail(w, rop, out_idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        if mode > 3 {
            fail(w, rop, out_idx, EC_NO_SUPPORT);
            return Ok(());
        }
        if matches!(target, Target::Folder(_)) && tag.ptype() != pt::BINARY {
            fail(w, rop, out_idx, EC_NO_SUPPORT);
            return Ok(());
        }
        let tag = if tag.ptype() == pt::UNSPECIFIED { tag.with_type(pt::BINARY) } else { tag };
        if !matches!(tag.ptype(), pt::UNICODE | pt::STRING8 | pt::BINARY | pt::OBJECT) {
            fail(w, rop, out_idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        // PtypObject properties (attachment data of embedded messages) are not streamable here.
        if tag.ptype() == pt::OBJECT {
            fail(w, rop, out_idx, EC_NO_SUPPORT);
            return Ok(());
        }
        let writable = mode & 0x03 != 0 && !matches!(target, Target::Logon);
        if writable && let Target::Folder(_) = target {
            // Folder properties are written with SetProperties only.
            fail(w, rop, out_idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        let existing = if mode & 0x03 == 2 { None } else { self.read_values(env, target, &[tag]).await.pop().flatten() };
        let buf = match existing {
            Some(v) => match stream_bytes(&v) {
                Some(b) => b,
                None => {
                    fail(w, rop, out_idx, ec::INVALID_PARAMETER);
                    return Ok(());
                }
            },
            None if mode & 0x03 == 0 => {
                fail(w, rop, out_idx, EC_NOT_FOUND);
                return Ok(());
            }
            None => Vec::new(),
        };
        let (owner, attach) = match target {
            Target::Attach(m, n) => (m, Some(n)),
            _ => (h, None),
        };
        // A created stream replaces the property when committed even if nothing is written to it.
        let dirty = mode & 0x03 == 2;
        let size = buf.len();
        match self.put_output(hs, out_idx, Obj::Stream(StreamObj { owner, tag, attach, buf, pos: 0, writable, dirty })) {
            Ok(_) => {
                ok(w, rop, out_idx);
                w.u32(size.min(u32::MAX as usize) as u32);
            }
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    fn stream_at(&mut self, hs: &[u32], idx: u8) -> Option<&mut StreamObj> {
        let h = self.handle_at(hs, idx)?;
        match self.objects.get_mut(&h)? {
            Obj::Stream(s) => Some(s),
            _ => None,
        }
    }

    fn rop_read_stream(&mut self, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let mut count = r.u16()? as usize;
        if count == 0xBABE {
            count = r.u32()? as usize;
        }
        let rop = id::READ_STREAM;
        let room = self.room_after(r).saturating_sub(1 + 1 + 4 + 2);
        let Some(s) = self.stream_at(hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let n = count.min(u16::MAX as usize).min(room).min(s.buf.len().saturating_sub(s.pos));
        let data = s.buf.get(s.pos..s.pos + n).unwrap_or_default().to_vec();
        s.pos += data.len();
        ok(w, rop, idx);
        w.u16(data.len() as u16).bytes(&data);
        Ok(())
    }

    fn rop_write_stream(&mut self, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let n = r.u16()? as usize;
        let data = r.bytes(n)?;
        let chained = if rop == id::WRITE_STREAM_EXTENDED { self.take_chained(r) } else { Vec::new() };
        let n = n + chained.iter().map(Vec::len).sum::<usize>();
        let h = self.handle_at(hs, idx);
        let Some(s) = self.stream_at(hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if !s.writable {
            fail(w, rop, idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        if s.pos.saturating_add(n) > MAX_STREAM {
            fail(w, rop, idx, EC_TOO_BIG);
            return Ok(());
        }
        if s.buf.len() < s.pos {
            s.buf.resize(s.pos, 0);
        }
        let end = s.pos + n;
        if s.buf.len() < end {
            s.buf.resize(end, 0);
        }
        for chunk in std::iter::once(data).chain(chained.iter().map(Vec::as_slice)) {
            s.buf[s.pos..s.pos + chunk.len()].copy_from_slice(chunk);
            s.pos += chunk.len();
        }
        s.dirty = true;
        if rop == id::WRITE_AND_COMMIT_STREAM
            && let Some(h) = h
        {
            self.commit_stream_handle(h);
        }
        ok(w, rop, idx);
        if rop == id::WRITE_STREAM_EXTENDED {
            w.u32(n as u32);
        } else {
            w.u16(n as u16);
        }
        Ok(())
    }

    fn rop_seek_stream(&mut self, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let origin = r.u8()?;
        let offset = r.i64()?;
        let rop = id::SEEK_STREAM;
        let Some(s) = self.stream_at(hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let base = match origin {
            0 => 0i64,
            1 => s.pos as i64,
            2 => s.buf.len() as i64,
            _ => {
                fail(w, rop, idx, ec::INVALID_PARAMETER);
                return Ok(());
            }
        };
        let pos = base.saturating_add(offset);
        if pos < 0 || pos as u64 > MAX_STREAM as u64 {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        s.pos = pos as usize;
        ok(w, rop, idx);
        w.u64(pos as u64);
        Ok(())
    }

    fn rop_set_stream_size(&mut self, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let size = r.u64()?;
        let rop = id::SET_STREAM_SIZE;
        let Some(s) = self.stream_at(hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if !s.writable {
            fail(w, rop, idx, EC_ACCESS_DENIED);
        } else if size > MAX_STREAM as u64 {
            fail(w, rop, idx, EC_TOO_BIG);
        } else {
            s.buf.resize(size as usize, 0);
            s.dirty = true;
            ok(w, rop, idx);
        }
        Ok(())
    }

    fn rop_get_stream_size(&mut self, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let rop = id::GET_STREAM_SIZE;
        match self.stream_at(hs, idx) {
            Some(s) => {
                let n = s.buf.len().min(u32::MAX as usize) as u32;
                ok(w, rop, idx);
                w.u32(n);
            }
            None => fail(w, rop, idx, EC_NULL_OBJECT),
        }
        Ok(())
    }

    fn rop_commit_stream(&mut self, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let rop = id::COMMIT_STREAM;
        match self.handle_at(hs, idx) {
            Some(h) if matches!(self.objects.get(&h), Some(Obj::Stream(_))) => {
                self.commit_stream_handle(h);
                ok(w, rop, idx);
            }
            _ => fail(w, rop, idx, EC_NULL_OBJECT),
        }
        Ok(())
    }

    fn rop_clone_stream(&mut self, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let rop = id::CLONE_STREAM;
        let Some(s) = self.stream_at(hs, in_idx) else {
            fail(w, rop, out_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let copy = StreamObj { owner: s.owner, tag: s.tag, attach: s.attach, buf: s.buf.clone(), pos: s.pos, writable: s.writable, dirty: false };
        match self.put_output(hs, out_idx, Obj::Stream(copy)) {
            Ok(_) => ok(w, rop, out_idx),
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    /// Writes the content of a modified stream back to the object it belongs to.
    pub(crate) fn commit_stream_handle(&mut self, h: u32) {
        let cpid = self.cpid;
        let Some(Obj::Stream(s)) = self.objects.get_mut(&h) else { return };
        if !s.dirty || !s.writable {
            return;
        }
        s.dirty = false;
        let (owner, tag, attach) = (s.owner, s.tag, s.attach);
        let Some(value) = value_from_stream(tag, &s.buf, cpid) else { return };
        let Some(Obj::Message(m)) = self.objects.get_mut(&owner) else { return };
        match attach {
            Some(num) => {
                if let Some(entry) = m.atts.iter_mut().find(|(n, _, _)| *n == num) {
                    apply_att_prop(&mut entry.1, &mut entry.2, tag.id(), Some(value));
                    m.atts_dirty = true;
                }
            }
            None => {
                m.deleted.retain(|d| *d != tag.id());
                m.pending.insert(tag.id(), value);
            }
        }
    }
}

// ---- PropertyName ------------------------------------------------------------------------------------------

fn read_property_name(r: &mut Reader<'_>) -> WireResult<Option<NamedPropKey>> {
    let kind = r.u8()?;
    match kind {
        0 => {
            let guid = r.guid()?;
            let lid = r.u32()?;
            Ok(Some(NamedPropKey::Lid { guid, lid }))
        }
        1 => {
            let guid = r.guid()?;
            let n = r.u8()? as usize;
            let raw = r.bytes(n)?;
            let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|u| *u != 0).collect();
            Ok(Some(NamedPropKey::Name { guid, name: String::from_utf16_lossy(&units) }))
        }
        0xFF => Ok(None),
        _ => Err(crate::wire::WireError::Invalid("unknown property name kind")),
    }
}

fn write_property_name(w: &mut Writer, k: Option<&NamedPropKey>) {
    match k {
        Some(NamedPropKey::Lid { guid, lid }) => {
            w.u8(0).guid(guid).u32(*lid);
        }
        Some(NamedPropKey::Name { guid, name }) => {
            let units: Vec<u16> = name.encode_utf16().take(127).chain(std::iter::once(0)).collect();
            w.u8(1).guid(guid).u8((units.len() * 2) as u8);
            for u in units {
                w.u16(u);
            }
        }
        None => {
            w.u8(0xFF);
        }
    }
}

#[allow(dead_code)]
fn _guid(_: Uuid) {}

/// The folder row a private folder EntryID (MS-OXCDATA 2.2.4.1, 46 bytes) of this mailbox names.
async fn folder_row_of_entry_id(env: &Env, entry: &[u8]) -> Option<i64> {
    let mut r = Reader::new(entry);
    let (flags, mailbox, kind, replica) = (r.u32().ok()?, r.guid().ok()?, r.u16().ok()?, r.guid().ok()?);
    let globcnt = r.bytes(6).ok()?;
    if entry.len() != 46 || flags != 0 || mailbox != env.identity.mailbox_guid || kind != 1 {
        return None;
    }
    let replid = env.identity.replid_for_guid(&replica)?;
    let mut g = [0u8; 8];
    g[2..].copy_from_slice(globcnt);
    env.folder_row(crate::ids::StoreId::new(replid, u64::from_be_bytes(g))).await
}

#[cfg(test)]
mod size_tests {
    use super::*;
    use crate::props::pt;

    fn tag(id: u16, t: u16) -> PropTag {
        PropTag::new(id, t)
    }

    fn unicode(chars: usize) -> Cell {
        Cell::Value(PropValue::Unicode("x".repeat(chars)))
    }

    fn size(c: &[Cell]) -> usize {
        c.iter().map(|c| match c {
            Cell::Value(PropValue::Unicode(s)) => s.len() * 2,
            Cell::Value(PropValue::Binary(b)) => b.len(),
            _ => 4,
        }).sum()
    }

    #[test]
    fn largest_value_is_dropped_until_the_row_fits() {
        let tags = [tag(0x6001, pt::UNICODE), tag(0x6002, pt::UNICODE), tag(0x6003, pt::BINARY)];
        let mut v = vec![unicode(1000), unicode(3000), Cell::Value(PropValue::Binary(vec![0; 2000]))];
        assert!(fit_values(&tags, &mut v, size, 5000));
        assert!(matches!(v[1], Cell::Error(ec::OUT_OF_MEMORY)), "the 6000 byte string went first");
        assert!(matches!(v[0], Cell::Value(_)) && matches!(v[2], Cell::Value(_)));
        // Room 0: everything of 255 bytes or more goes, the row still does not fit: the caller reports a small buffer.
        let mut v = vec![unicode(1000), unicode(10)];
        assert!(!fit_values(&tags[..2], &mut v, size, 0));
        assert!(matches!(v[1], Cell::Value(_)), "values below 255 bytes are never dropped");
    }

    #[test]
    fn dropping_a_body_drops_the_other_bodies_when_all_three_are_asked() {
        let tags = [tag(0x1000, pt::UNICODE), tag(0x1013, pt::BINARY), tag(0x1009, pt::BINARY)];
        let mut v = vec![unicode(100), Cell::Value(PropValue::Binary(vec![0; 9000])), Cell::Value(PropValue::Binary(vec![0; 10]))];
        assert!(fit_values(&tags, &mut v, size, 1000));
        assert!(v.iter().all(|c| matches!(c, Cell::Error(ec::OUT_OF_MEMORY))));
    }

    #[test]
    fn body_and_attachment_data_use_one_chunk_other_values_the_large_value_threshold() {
        let text = |n: usize| PropValue::Unicode("y".repeat(n));
        assert!(!too_big_for_row(Target::Message(1), BODY_TEXT, &text(4075)));
        assert!(too_big_for_row(Target::Message(1), BODY_TEXT, &text(4076)));
        assert!(!too_big_for_row(Target::Message(1), BODY_HTML, &PropValue::Binary(vec![0; 8080])));
        assert!(too_big_for_row(Target::Message(1), BODY_HTML, &PropValue::Binary(vec![0; 8081])));
        assert!(!too_big_for_row(Target::Attach(1, 0), 0x3701, &PropValue::Binary(vec![0; 8150])));
        assert!(too_big_for_row(Target::Attach(1, 0), 0x3701, &PropValue::Binary(vec![0; 8151])));
        assert!(!too_big_for_row(Target::Message(1), 0x6001, &text(32768)));
        assert!(too_big_for_row(Target::Message(1), 0x6001, &text(32769)));
        assert!(!too_big_for_row(Target::Message(1), 0x6002, &PropValue::Binary(vec![0; 65534])));
        assert!(too_big_for_row(Target::Message(1), 0x6002, &PropValue::Binary(vec![0; 65535])));
    }

    #[test]
    fn a_single_non_native_body_is_not_enough_memory() {
        let t = [tag(0x1000, pt::UNICODE)];
        let mut c = [Cell::Value(PropValue::Unicode("plain".into()))];
        fixup_body(&t, &mut c, Native::Html);
        assert!(matches!(c[0], Cell::Error(ec::OUT_OF_MEMORY)));
        let mut c = [Cell::Value(PropValue::Unicode("plain".into()))];
        fixup_body(&t, &mut c, Native::Plain);
        assert!(matches!(c[0], Cell::Value(_)));
        // Text and RTF of an HTML message: both need a conversion, RtfInSync is true.
        let t = [tag(0x1000, pt::UNICODE), tag(0x1009, pt::BINARY), tag(RTF_IN_SYNC, pt::BOOLEAN)];
        let mut c = [Cell::Error(EC_NOT_FOUND), Cell::Error(EC_NOT_FOUND), Cell::Error(EC_NOT_FOUND)];
        fixup_body(&t, &mut c, Native::Html);
        assert!(matches!(c[0], Cell::Error(ec::OUT_OF_MEMORY)) && matches!(c[1], Cell::Error(ec::OUT_OF_MEMORY)));
        assert!(matches!(c[2], Cell::Value(PropValue::Bool(true))));
    }
}
