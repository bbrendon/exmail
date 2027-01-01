//! Message ROPs (MS-OXCMSG): open, create, save, recipients, attachments, read flags, submission.
//!
//! A message object keeps client edits (property values, recipients, attachments) in memory until
//! RopSaveChangesMessage. Saving folds the edits into the stored message: MIME-managed properties are written
//! into the RFC 5322 message, PIM-managed ones into the `ex-pim` model, everything else goes to the item overlay.

use crate::env::Env;
use crate::read_flag;
use crate::ids::StoreId;
use crate::mimeview::{Att, MimeDoc, Person};
use crate::objects::{AttObj, MAX_ATTACHMENTS, MAX_RECIPIENTS, MsgObj, Obj};
use crate::meetmsg;
use crate::pim;
use crate::props::{Cell, PropTag, PropValue, Style, decode_string8, ec, pt, read_row, write_row};
use crate::pv::{self, PropMap};
use crate::rop::{EC_ACCESS_DENIED, EC_ERROR, EC_NOT_FOUND, EC_NULL_OBJECT, EmsmdbSession, fail, ok};
use crate::rights::sd;
use crate::rop_prop::is_computed;
use crate::ropids as id;
use crate::table::{Source, TableObj};
use crate::view::{self, ItemView, MSGFLAG_READ, MSGFLAG_UNSENT, RCPT_BCC, RCPT_CC, RCPT_TO, Recip};
use crate::wire::{Reader, WireResult, Writer};
use ex_store::{Flags, MessageUpdate, NewMessage, PropBlob};

/// `ecNoRecipients` (MAPI_E_NO_RECIPIENTS).
const EC_NO_RECIPIENTS: u32 = 0x8004_0607;
/// `ecSendAsDenied`.
const EC_SEND_AS_DENIED: u32 = 0x0000_04DC;
/// `ecQuotaExceeded` (1241) and `ecShutoffQuotaExceeded` (1245): Exchange `ErrorCodeValue`, same numbers on the wire.
const EC_QUOTA_EXCEEDED: u32 = 0x0000_04D9;
const EC_SHUTOFF_QUOTA_EXCEEDED: u32 = 0x0000_04DD;
/// `ecMaxSubmissionExceeded` (1242): a message over the public folder's `MaxItemSize`, or submitted over the send limit
/// (MapiMessage.EnforceMaxSaveSize).
const EC_MAX_SUBMISSION_EXCEEDED: u32 = 0x0000_04DA;


const SAVE_FORCE: u8 = 0x08;

// ---- reading -------------------------------------------------------------------------------------------------

fn names_of(recips: &[Recip], ty: u8) -> String {
    recips.iter().filter(|r| r.rtype == ty).map(|r| r.display().to_owned()).collect::<Vec<_>>().join("; ")
}

fn default_class_for(folder_class: &str) -> &'static str {
    match folder_class.to_ascii_lowercase().as_str() {
        c if c.starts_with("ipf.appointment") => "IPM.Appointment",
        c if c.starts_with("ipf.contact") => "IPM.Contact",
        c if c.starts_with("ipf.task") => "IPM.Task",
        c if c.starts_with("ipf.stickynote") => "IPM.StickyNote",
        _ => "IPM.Note",
    }
}

/// Empties an open message an upload is about to write: the properties, the recipients and the attachments it had are
/// gone from it, and come back only as the client writes them. Nothing is stored before the save.
pub(crate) async fn scrub(env: &Env, m: &mut MsgObj) {
    // The files of an appointment, contact or task Outlook was never shown are not its to remove.
    let kept = match &m.item {
        Some(v) if v.item.blob.is_none() => pim::unseen_files(&v.item.item_class, &v.item.props),
        _ => Vec::new(),
    };
    let mut gone: Vec<u16> = msg_tags(env, m).await.into_iter().map(PropTag::id).collect();
    gone.extend([view::id::FLAG_STATUS, view::id::ICON_INDEX, view::id::LAST_VERB]);
    // Everything stored beside the message, listed or not.
    gone.extend(m.item.iter().flat_map(|v| v.overlay.keys().copied()));
    gone.extend(env.named.id_of(view::keywords_def()));
    gone.retain(|id| !survives_scrub(*id));
    gone.sort_unstable();
    gone.dedup();
    m.deleted = gone;
    m.pending.clear();
    (m.atts, m.atts_dirty, m.next_attach) = (kept, true, 0);
    (m.recips, m.recips_dirty) = (Vec::new(), true);
    m.embedded.clear();
    m.scrubbed = true;
    let Some(view) = m.item.as_ref() else { return };
    // InitializeMessage: Importance, Priority, Sensitivity, no receipts asked for, and MSGFLAG_UNSENT until the client says.
    let read = if view.item.flags.contains(Flags::SEEN) { MSGFLAG_READ } else { 0 };
    let mut initial = vec![(0x0017, PropValue::I32(1)), (0x0026, PropValue::I32(0)), (0x0036, PropValue::I32(0)), (0x0029, PropValue::Bool(false)), (0x0023, PropValue::Bool(false))];
    if !m.associated {
        initial.push((0x0E07, PropValue::I32(read | MSGFLAG_UNSENT)));
    }
    if view.item.blob.is_some() {
        let domain = env.identity.address.rsplit('@').next().unwrap_or_default();
        initial.push((0x1035, PropValue::Unicode(format!("<{}@{domain}>", uuid::Uuid::new_v4().simple()))));
        m.class = "IPM.Note".into();
        initial.push((0x001A, PropValue::Unicode(m.class.clone())));
    }
    for (id, v) in initial {
        m.deleted.retain(|d| *d != id);
        m.pending.insert(id, v);
    }
}

/// What stays on a scrubbed message: what the server computes (ids, keys, change numbers, sizes, creation time), the read
/// state (a column of its own), the class (replaced, not removed), and the times the store cannot be without.
fn survives_scrub(id: u16) -> bool {
    is_computed(id) || crate::ics_sync::is_internal(id) || matches!(id, 0x001A | 0x0E07 | 0x0E69 | 0x0039)
}

/// Whether the client, having written a scrubbed message again, left its message file's content as it was.
fn same_content(old: &MimeDoc, new: &MimeDoc) -> bool {
    let person = |p: &Person| (if p.name.is_empty() { p.email.clone() } else { p.name.clone() }, p.email.to_ascii_lowercase());
    let people = |l: &[Person]| l.iter().map(person).collect::<Vec<_>>();
    let id = |s: &Option<String>| s.as_deref().map(|s| s.trim().trim_matches(['<', '>']).to_owned());
    old.subject == new.subject
        && old.from.as_ref().map(person) == new.from.as_ref().map(person)
        && old.sender.as_ref().map(person) == new.sender.as_ref().map(person)
        && people(&old.to) == people(&new.to)
        && people(&old.cc) == people(&new.cc)
        && people(&old.bcc) == people(&new.bcc)
        && people(&old.reply_to) == people(&new.reply_to)
        && old.text == new.text
        && old.html == new.html
        && old.attachments.len() == new.attachments.len()
        && old.attachments.iter().zip(&new.attachments).all(|(a, b)| (&a.name, &a.data, a.inline, a.is_message, &a.content_id) == (&b.name, &b.data, b.inline, b.is_message, &b.content_id))
        && id(&old.message_id) == id(&new.message_id)
        && id(&old.in_reply_to) == id(&new.in_reply_to)
        && id(&old.references) == id(&new.references)
        && old.importance.unwrap_or(1) == new.importance.unwrap_or(1)
        && old.sensitivity.unwrap_or(0) == new.sensitivity.unwrap_or(0)
        && old.read_receipt_to.is_some() == new.read_receipt_to.is_some()
        && old.date == new.date
        && old.smime == new.smime
}

/// Whether the client wrote back the bodies it was given: each one it wrote is the one the message shows.
async fn same_bodies(env: &Env, m: &mut MsgObj) -> bool {
    let mut sent = false;
    for (id, ptype) in [(0x1000, pt::UNICODE), (0x1013, pt::BINARY), (crate::rtf::RTF, pt::BINARY)] {
        let Some(v) = m.pending.get(&id).cloned() else { continue };
        let tag = PropTag::new(id, ptype);
        let Some(view) = m.item.as_mut() else { return false };
        let shown = view.get(env, tag).await;
        let text = |v: Option<PropValue>| match v {
            Some(PropValue::Unicode(s)) => Some(s.replace("\r\n", "\n").trim_end_matches('\0').to_owned().into_bytes()),
            Some(PropValue::Binary(b)) => Some(b),
            _ => None,
        };
        if text(pv::coerce(&v, tag, env.cpid)) != text(shown) {
            return false;
        }
        sent = true;
    }
    sent
}

/// `SetReadFlag` of a stored message: its receipts, then its read state. Returns the message as it is afterwards.
async fn set_stored_read_flag(env: &Env, item: i64, plan: &read_flag::Plan) -> Result<ex_store::Item, u32> {
    let it = env.store().item(env.account(), item).await.map_err(|_| EC_NOT_FOUND)?;
    let now = read_flag::receipts(env, item, it.flags, plan).await?;
    let mut it = env.store().item(env.account(), item).await.map_err(|_| EC_ERROR)?;
    it.flags = now;
    let Some(read) = plan.read.filter(|read| *read != now.contains(Flags::SEEN)) else {
        return Ok(it);
    };
    let want = if read { now.with(Flags::SEEN) } else { now.without(Flags::SEEN) };
    // In a public folder the read state is the user's own (`MapiMessage.SetReadFlag` with per-user tracking).
    if env.public {
        env.store().set_public_read(env.access.user, item, read).await.map_err(|_| EC_ERROR)?;
        it.flags = want;
        return Ok(it);
    }
    env.store().set_flags(env.account(), item, want, None).await.map_err(|_| EC_ERROR)
}

/// The value of a property of an open message: pending edits first, then the stored message.
pub(crate) async fn msg_get(env: &Env, m: &mut MsgObj, tag: PropTag) -> Option<PropValue> {
    let id = tag.id();
    if let Some(v) = m.pending.get(&id) {
        return pv::coerce(v, tag, env.cpid);
    }
    if m.deleted.contains(&id) {
        return None;
    }
    // Recipient-derived and attachment-derived values follow unsaved edits.
    if m.recips_dirty {
        let v = match id {
            0x0E04 => Some(names_of(&m.recips, RCPT_TO)),
            0x0E03 => Some(names_of(&m.recips, RCPT_CC)),
            0x0E02 => Some(names_of(&m.recips, RCPT_BCC)),
            _ => None,
        };
        if let Some(v) = v {
            return pv::coerce(&PropValue::Unicode(v), tag, env.cpid);
        }
    }
    if m.atts_dirty && id == 0x0E1B {
        return Some(PropValue::Bool(!m.atts.is_empty()));
    }
    if let Some(view) = m.item.as_mut() {
        if id == 0x001A && m.class != view.item.item_class {
            return pv::coerce(&PropValue::Unicode(m.class.clone()), tag, env.cpid);
        }
        return view.get(env, tag).await;
    }
    let v = match id {
        0x001A => PropValue::Unicode(m.class.clone()),
        0x0E07 => PropValue::I32(MSGFLAG_UNSENT),
        0x0FFE => PropValue::I32(view::OBJECT_MESSAGE),
        0x0E08 => PropValue::I32(0),
        0x0E1B => PropValue::Bool(!m.atts.is_empty()),
        0x0FF4 => PropValue::I32(3),
        0x0E04 => PropValue::Unicode(names_of(&m.recips, RCPT_TO)),
        0x0E03 => PropValue::Unicode(names_of(&m.recips, RCPT_CC)),
        0x0E02 => PropValue::Unicode(names_of(&m.recips, RCPT_BCC)),
        0x0E69 => PropValue::Bool(false),
        _ => return None,
    };
    pv::coerce(&v, tag, env.cpid)
}

/// The body format the message stores (`BodyHelper.GetCurrentNativeBody`): HTML when there is HTML, else RTF, else plain text.
pub(crate) async fn native_body(env: &Env, m: &mut MsgObj) -> crate::rop_prop::Native {
    use crate::rop_prop::Native;
    if m.pending.contains_key(&0x1013) {
        return Native::Html;
    }
    if m.pending.contains_key(&0x1009) {
        return Native::Rtf;
    }
    if m.pending.contains_key(&0x1000) {
        return Native::Plain;
    }
    let Some(view) = m.item.as_mut() else { return Native::Undefined };
    if view.rtf_native(env).await && !m.deleted.contains(&crate::rtf::RTF) {
        return Native::Rtf;
    }
    if view.is_mime() {
        return match view.doc(env).await {
            Some(d) if d.html.is_some() => Native::Html,
            Some(d) if d.text.as_ref().is_some_and(|t| !t.is_empty()) => Native::Plain,
            _ => Native::Undefined,
        };
    }
    if view.get(env, PropTag::new(0x1013, pt::BINARY)).await.is_some() {
        return Native::Html;
    }
    if view.get(env, PropTag::new(0x1000, pt::UNICODE)).await.is_some() { Native::Plain } else { Native::Undefined }
}

pub(crate) async fn msg_tags(env: &Env, m: &mut MsgObj) -> Vec<PropTag> {
    let mut tags = match m.item.as_mut() {
        Some(v) => v.tags(env).await,
        None => vec![PropTag::new(0x001A, pt::UNICODE), PropTag::new(0x0E07, pt::LONG), PropTag::new(0x0FFE, pt::LONG)],
    };
    for (id, v) in &m.pending {
        tags.retain(|t| t.id() != *id);
        tags.push(PropTag::new(*id, v.ptype()));
    }
    tags.retain(|t| !m.deleted.contains(&t.id()));
    tags
}

// ---- recipient rows ------------------------------------------------------------------------------------------

/// A parsed RecipientRow (MS-OXCDATA 2.8.3).
#[derive(Debug, Default)]
struct RecipRow {
    /// The row's RecipientFlags.
    flags: u16,
    name: String,
    email: String,
    x500: Option<String>,
    addr_type: Option<String>,
    display_type: Option<u8>,
    simple_name: Option<String>,
    transmittable_name: Option<String>,
    props: PropMap,
}

fn read_flagged_string(r: &mut Reader<'_>, unicode: bool, cpid: u32) -> WireResult<String> {
    if unicode { r.utf16z() } else { Ok(decode_string8(r.cstr()?, cpid)) }
}

fn parse_recipient_row(r: &mut Reader<'_>, cols: &[PropTag], cpid: u32) -> WireResult<RecipRow> {
    let flags = r.u16()?;
    let kind = flags & 0x0007;
    let unicode = flags & 0x0200 != 0;
    let mut row = RecipRow { flags, ..RecipRow::default() };
    if kind == 1 {
        let prefix_used = r.u8()?;
        let display_type = r.u8()?;
        let dn = String::from_utf8_lossy(r.cstr()?).into_owned();
        // The DN prefix given at Connect is empty, so a DN that uses part of it is stale: the recipient is kept by name, to be resolved again.
        if prefix_used == 0 {
            row.display_type = Some(display_type);
            row.x500 = Some(dn);
            row.addr_type = Some("EX".to_owned());
        }
    }
    if kind == 6 || kind == 7 {
        let n = r.u16()? as usize;
        r.skip(n)?;
        let n = r.u16()? as usize;
        r.skip(n)?;
    }
    if kind == 0 && flags & 0x8000 != 0 {
        row.addr_type = Some(String::from_utf8_lossy(r.cstr()?).into_owned());
    }
    if flags & 0x0008 != 0 {
        row.email = read_flagged_string(r, unicode, cpid)?;
    }
    if flags & 0x0010 != 0 {
        row.name = read_flagged_string(r, unicode, cpid)?;
    }
    if flags & 0x0400 != 0 {
        row.simple_name = Some(read_flagged_string(r, unicode, cpid)?);
    }
    if flags & 0x0020 != 0 {
        row.transmittable_name = Some(read_flagged_string(r, unicode, cpid)?);
    }
    if kind == 3 {
        row.addr_type.get_or_insert_with(|| "SMTP".to_owned());
    }
    let n = r.u16()? as usize;
    if n > cols.len() {
        return Err(crate::wire::WireError::Invalid("recipient column count"));
    }
    let cells = read_row(r, &cols[..n], Style::Rop)?;
    for (tag, cell) in cols.iter().zip(cells) {
        if let Cell::Value(v) = cell {
            row.props.insert(tag.id(), v);
        }
    }
    if row.name.is_empty()
        && let Some(n) = str_prop(&row.props, 0x3001, cpid)
    {
        row.name = n;
    }
    Ok(row)
}

fn str_prop(m: &PropMap, id: u16, cpid: u32) -> Option<String> {
    match m.get(&id)? {
        PropValue::Unicode(s) => Some(s.clone()),
        PropValue::Str8(b) => Some(decode_string8(b, cpid)),
        _ => None,
    }
}

/// A recipient row as Exchange writes it from the recipient's properties (RecipientTranslator.GetRecipientRow): the
/// address type picks the address part (an Exchange recipient carries its legacy DN and display type there and no
/// email address), the flags come from GetRecipientFlags.
fn write_recipient_row(w: &mut Writer, rc: &Recip, cols: &[PropTag], cpid: u32) {
    let text = |id: u16| match view::recip_prop(rc, PropTag::new(id, pt::UNICODE), cpid) {
        Some(PropValue::Unicode(s)) => Some(s),
        _ => None,
    };
    let flag = |id: u16| matches!(view::recip_prop(rc, PropTag::new(id, pt::BOOLEAN), cpid), Some(PropValue::Bool(true)));
    let addr_type = rc.extra.get(&0x3002).and_then(|_| text(0x3002)).or_else(|| (!rc.email.is_empty()).then(|| "SMTP".to_owned()));
    let display = rc.display().to_owned();
    // PR_TRANSMITABLE_DISPLAY_NAME (RecipientSchema.TransmittableDisplayName).
    let transmittable = text(0x3A20);
    let mut flags: u16 = 0x0200 | 0x0010;
    if flag(0x0E0F) {
        flags |= 0x0080; // Responsibility
    }
    if !flag(0x3A40) {
        flags |= 0x0100; // SendNoRichInformation
    }
    let same = transmittable.as_deref() == Some(display.as_str());
    if same {
        flags |= 0x0040; // TransmitSameAsDisplayName
    }
    let mut head = Writer::new();
    let mut email = None;
    match addr_type.as_deref().map(str::to_ascii_uppercase).as_deref() {
        Some("EX") => {
            flags |= 0x0001;
            let display_type = match view::recip_prop(rc, PropTag::new(0x3900, pt::LONG), cpid) {
                Some(PropValue::I32(d)) => d as u8,
                _ => 0,
            };
            head.u8(0).u8(display_type).bytes(text(0x3003).unwrap_or_default().as_bytes()).u8(0);
        }
        None => {}
        Some(t) => {
            match t {
                "SMTP" => flags |= 0x0003,
                "MSMAIL" => flags |= 0x0002,
                "FAX" => flags |= 0x0004,
                "PROFS" => flags |= 0x0005,
                _ => {
                    flags |= 0x8000;
                    head.bytes(addr_type.as_deref().unwrap_or_default().as_bytes()).u8(0);
                }
            }
            email = Some(rc.email.clone());
        }
    }
    let simple = text(0x39FF);
    if email.is_some() {
        flags |= 0x0008;
    }
    if simple.is_some() {
        flags |= 0x0400;
    }
    let transmittable = transmittable.filter(|_| !same);
    if transmittable.is_some() {
        flags |= 0x0020;
    }
    let mut row = Writer::new();
    row.u16(flags).bytes(head.as_slice());
    for s in [email.as_deref(), Some(display.as_str()), simple.as_deref(), transmittable.as_deref()].into_iter().flatten() {
        row.utf16z(s);
    }
    row.u16(cols.len() as u16);
    let cells: Vec<Cell> = cols.iter().map(|t| view::recip_prop(rc, *t, cpid).map_or(Cell::not_found(), Cell::Value)).collect();
    write_row(&mut row, cols, &cells, Style::Rop);
    let row = row.into_vec();
    w.u16(row.len().min(u16::MAX as usize) as u16).bytes(&row);
}

/// A TypedString as Exchange writes it (WriterRopExtensions.WriteFormattedString): empty, else "reduced Unicode" (one
/// byte per character) when every character is at most U+00FF (ReducedUnicodeEncoding.IsStringConvertible), else
/// UTF-16.
fn typed_string(w: &mut Writer, s: &str) {
    if s.is_empty() {
        w.u8(0x01);
    } else if s.chars().all(|c| u32::from(c) <= 0xFF) {
        w.u8(0x03);
        for c in s.chars() {
            w.u8(u32::from(c) as u8);
        }
        w.u8(0);
    } else {
        w.u8(0x04).utf16z(s);
    }
}

/// The part of the OpenMessage response after the result code (also used by ReloadCachedInformation).
async fn message_tail(env: &Env, m: &mut MsgObj, w: &mut Writer) {
    let subject = match msg_get(env, m, PropTag::new(0x0037, pt::UNICODE)).await {
        Some(PropValue::Unicode(s)) => s,
        _ => String::new(),
    };
    let (prefix, normalized) = pv::split_subject(&subject);
    w.u8(1);
    typed_string(w, &prefix);
    typed_string(w, &normalized);
    w.u16(m.recips.len().min(u16::MAX as usize) as u16);
    crate::props::write_tag_array16(w, &m.recip_cols);
    let shown = m.recips.len().min(255);
    w.u8(shown as u8);
    for rc in m.recips.iter().take(shown) {
        w.u8(rc.rtype).u16(env.cpid as u16).u16(0);
        write_recipient_row(w, rc, &m.recip_cols, env.cpid);
    }
}

// ---- the handlers --------------------------------------------------------------------------------------------

impl EmsmdbSession {
    fn msg_at(&mut self, hs: &[u32], idx: u8) -> Option<(u32, &mut MsgObj)> {
        let h = self.handle_at(hs, idx)?;
        match self.objects.get_mut(&h)? {
            Obj::Message(m) => Some((h, m)),
            _ => None,
        }
    }

    pub(crate) async fn dispatch_msg(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        match rop {
            id::OPEN_MESSAGE => self.rop_open_message(env, r, hs, w).await,
            id::CREATE_MESSAGE => self.rop_create_message(env, r, hs, w).await,
            id::SAVE_CHANGES_MESSAGE => self.rop_save_changes(env, r, hs, w).await,
            id::REMOVE_ALL_RECIPIENTS => {
                let _logon = r.u8()?;
                let idx = r.u8()?;
                r.skip(4)?;
                match self.msg_at(hs, idx) {
                    Some((_, m)) => {
                        m.recips.clear();
                        m.recips_dirty = true;
                        ok(w, rop, idx);
                    }
                    None => fail(w, rop, idx, EC_NULL_OBJECT),
                }
                Ok(())
            }
            id::MODIFY_RECIPIENTS => self.rop_modify_recipients(env, r, hs, w).await,
            id::READ_RECIPIENTS => self.rop_read_recipients(env, r, hs, w),
            id::RELOAD_CACHED_INFORMATION => {
                let _logon = r.u8()?;
                let idx = r.u8()?;
                r.skip(2)?;
                let Some(h) = self.handle_at(hs, idx) else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                if let Some(Obj::Message(mut m)) = self.objects.remove(&h) {
                    ok(w, rop, idx);
                    message_tail(env, &mut m, w).await;
                    self.objects.insert(h, Obj::Message(m));
                } else {
                    fail(w, rop, idx, EC_NULL_OBJECT);
                }
                Ok(())
            }
            id::SET_MESSAGE_READ_FLAG => self.rop_set_message_read_flag(env, r, hs, w).await,
            id::GET_MESSAGE_STATUS | id::SET_MESSAGE_STATUS => self.rop_message_status(env, rop, r, hs, w).await,
            id::SET_MESSAGE_FLAGS => self.rop_set_message_flags(env, r, hs, w).await,
            id::GET_ATTACHMENT_TABLE => {
                let _logon = r.u8()?;
                let in_idx = r.u8()?;
                let out_idx = r.u8()?;
                let _flags = r.u8()?;
                let Some((_, m)) = self.msg_at(hs, in_idx) else {
                    fail(w, rop, out_idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                let snapshot = m.atts.clone();
                match self.put_output(hs, out_idx, Obj::Table(Box::new(TableObj::new(Source::Attachments(snapshot))))) {
                    Ok(_) => ok(w, rop, out_idx),
                    Err(code) => fail(w, rop, out_idx, code),
                }
                Ok(())
            }
            id::OPEN_ATTACHMENT => {
                let _logon = r.u8()?;
                let in_idx = r.u8()?;
                let out_idx = r.u8()?;
                let _mode = r.u8()?;
                let num = r.u32()?;
                let Some((h, m)) = self.msg_at(hs, in_idx) else {
                    fail(w, rop, out_idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                if !m.atts.iter().any(|(n, _, _)| *n == num) {
                    fail(w, rop, out_idx, EC_NOT_FOUND);
                    return Ok(());
                }
                match self.put_output(hs, out_idx, Obj::Attachment(AttObj { msg: h, num })) {
                    Ok(_) => ok(w, rop, out_idx),
                    Err(code) => fail(w, rop, out_idx, code),
                }
                Ok(())
            }
            id::CREATE_ATTACHMENT => {
                let _logon = r.u8()?;
                let in_idx = r.u8()?;
                let out_idx = r.u8()?;
                let Some((h, m)) = self.msg_at(hs, in_idx) else {
                    fail(w, rop, out_idx, EC_NULL_OBJECT);
                    return Ok(());
                };
                if m.read_only {
                    fail(w, rop, out_idx, EC_ACCESS_DENIED);
                    return Ok(());
                }
                if m.atts.len() >= MAX_ATTACHMENTS {
                    fail(w, rop, out_idx, ec::OUT_OF_MEMORY);
                    return Ok(());
                }
                let num = m.next_attach;
                m.next_attach += 1;
                m.atts.push((num, Att { content_type: "application/octet-stream".into(), ..Att::default() }, PropMap::new()));
                m.atts_dirty = true;
                match self.put_output(hs, out_idx, Obj::Attachment(AttObj { msg: h, num })) {
                    Ok(_) => {
                        ok(w, rop, out_idx);
                        w.u32(num);
                    }
                    Err(code) => fail(w, rop, out_idx, code),
                }
                Ok(())
            }
            id::DELETE_ATTACHMENT => {
                let _logon = r.u8()?;
                let idx = r.u8()?;
                let num = r.u32()?;
                match self.msg_at(hs, idx) {
                    Some((_, m)) if !m.read_only => {
                        let before = m.atts.len();
                        m.atts.retain(|(n, _, _)| *n != num);
                        if m.atts.len() == before {
                            fail(w, rop, idx, EC_NOT_FOUND);
                        } else {
                            m.atts_dirty = true;
                            ok(w, rop, idx);
                        }
                    }
                    Some(_) => fail(w, rop, idx, EC_ACCESS_DENIED),
                    None => fail(w, rop, idx, EC_NULL_OBJECT),
                }
                Ok(())
            }
            id::SAVE_CHANGES_ATTACHMENT => {
                let _logon = r.u8()?;
                let resp_idx = r.u8()?;
                let in_idx = r.u8()?;
                let _flags = r.u8()?;
                // Attachment edits live in the message until it is saved.
                if self.handle_at(hs, in_idx).is_some() {
                    ok(w, rop, resp_idx);
                } else {
                    fail(w, rop, resp_idx, EC_NULL_OBJECT);
                }
                Ok(())
            }
            id::SUBMIT_MESSAGE | id::TRANSPORT_SEND => self.rop_submit(env, rop, r, hs, w).await,
            id::ABORT_SUBMIT => self.rop_abort_submit(env, r, hs, w).await,
            id::OPEN_EMBEDDED_MESSAGE => self.rop_open_embedded(env, r, hs, w).await,
            // GetValidAttachments.
            _ => self.rop_not_supported(rop, r, hs, w),
        }
    }

    /// OpenEmbeddedMessage on an attachment: the message of an exception attachment (the series' occurrence with the
    /// exception's values), or a message the client is writing for an attachment it created.
    async fn rop_open_embedded(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let _cpid = r.u16()?;
        let mode = r.u8()?;
        let rop = id::OPEN_EMBEDDED_MESSAGE;
        let Some((parent, num)) = self.handle_at(hs, in_idx).and_then(|h| match self.objects.get(&h) {
            Some(Obj::Attachment(a)) => Some((a.msg, a.num)),
            _ => None,
        }) else {
            fail(w, rop, out_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let Some(Obj::Message(p)) = self.objects.get(&parent) else {
            fail(w, rop, out_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let Some((_, att, _)) = p.atts.iter().find(|(n, _, _)| *n == num) else {
            fail(w, rop, out_idx, EC_NOT_FOUND);
            return Ok(());
        };
        if !att.is_message {
            fail(w, rop, out_idx, EC_NOT_FOUND);
            return Ok(());
        }
        let read_only = p.read_only || mode & 0x03 == 0;
        let mut m = MsgObj {
            folder: p.folder,
            item: None,
            class: pim::EXCEPTION_CLASS.to_owned(),
            associated: false,
            pending: PropMap::new(),
            deleted: Vec::new(),
            recips: Vec::new(),
            recips_dirty: false,
            atts: Vec::new(),
            atts_dirty: false,
            next_attach: 0,
            read_only,
            ro_mode: false,
            scrubbed: false, import: None,
            embedded_of: Some((parent, num)),
            embedded: Default::default(), recip_cols: Vec::new(),
        };
        if let Some(original) = pim::exception_original(att)
            && let Some(series) = p.item.as_ref()
        {
            let Some(item) = pim::exception_item(&series.item, original) else {
                fail(w, rop, out_idx, EC_NOT_FOUND);
                return Ok(());
            };
            let overlay = pim::exception_overlay(&item, original, &env.named);
            m.atts = pim::file_attachments(&item.item_class, &item.props, 0);
            m.next_attach = m.atts.len() as u32;
            let mut view = ItemView::new(item, overlay);
            view.embedded = true;
            m.item = Some(view);
            m.class = pim::EXCEPTION_CLASS.to_owned();
        } else if let Some(saved) = p.embedded.get(&num) {
            m.pending = saved.clone();
        } else if !att.data.is_empty() {
            // An attached message of a stored message (a message/rfc822 part): the message the part holds.
            let received = p.item.as_ref().map_or_else(chrono::Utc::now, |v| v.item.received_at);
            let view = crate::ics_sync::embedded_view(env.account(), p.folder, received, &att.data);
            let doc = MimeDoc::parse_as(&att.data, &view.item.item_class);
            m.recips = view::recipients_of_item(&doc, &view.item.props);
            m.atts = doc.attachments.iter().enumerate().map(|(i, a)| (i as u32, a.clone(), PropMap::new())).collect();
            m.next_attach = m.atts.len() as u32;
            m.class = view.item.item_class.clone();
            m.item = Some(view);
        }
        // What the client wrote for this attachment before is its pending state.
        let mut body = Writer::new();
        message_tail(env, &mut m, &mut body).await;
        match self.put_output(hs, out_idx, Obj::Message(Box::new(m))) {
            Ok(_) => {
                ok(w, rop, out_idx);
                // Reserved, then the message id (an embedded message has none of its own).
                w.u8(0);
                w.u64(0);
                w.bytes(body.as_slice());
            }
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    async fn rop_open_message(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let _cpid = r.u16()?;
        let fid = StoreId::read(r)?;
        let mode = r.u8()?;
        let mid = StoreId::read(r)?;
        let rop = id::OPEN_MESSAGE;
        if self.handle_at(hs, in_idx).is_none() {
            fail(w, rop, out_idx, EC_NULL_OBJECT);
            return Ok(());
        }
        let (Some(mut folder), Some(row)) = (env.folder_row(fid).await, env.item_row(mid).await) else {
            fail(w, rop, out_idx, EC_NOT_FOUND);
            return Ok(());
        };
        // Lab: a message listed by a search folder opens through the search folder id as well as through its own folder.
        if env.folders.search(folder).is_some() {
            match env.store().item(env.account(), row).await {
                Ok(it) => folder = it.folder_id,
                Err(_) => {
                    fail(w, rop, out_idx, EC_NOT_FOUND);
                    return Ok(());
                }
            }
        }
        let mut m = match load_message(env, folder, row).await {
            Ok(m) => m,
            Err(code) => {
                fail(w, rop, out_idx, code);
                return Ok(());
            }
        };
        // Read-only needs ReadProperty, read-write any of WriteBody, WriteProperty and
        // WriteAttributes; best access settles for read-only.
        let creator = env.is_creator(row).await;
        let write_ok = env.message_allows(folder, creator, sd::WRITE_BODY | sd::WRITE_PROPERTY | sd::WRITE_ATTRIBUTES, false);
        let read_ok = env.message_allows(folder, creator, sd::READ_PROPERTY, false);
        match mode & 0x03 {
            0x01 if !write_ok => {
                fail(w, rop, out_idx, EC_ACCESS_DENIED);
                return Ok(());
            }
            0x03 if !write_ok && read_ok => m.read_only = true,
            0x03 if !write_ok => {
                fail(w, rop, out_idx, EC_ACCESS_DENIED);
                return Ok(());
            }
            _ if !read_ok => {
                fail(w, rop, out_idx, EC_ACCESS_DENIED);
                return Ok(());
            }
            // SetProperties and SaveChangesMessage on it.
            0x00 => {
                m.read_only = true;
                m.ro_mode = true;
            }
            _ => {}
        }
        let mut body = Writer::new();
        message_tail(env, &mut m, &mut body).await;
        match self.put_output(hs, out_idx, Obj::Message(Box::new(m))) {
            Ok(_) => {
                ok(w, rop, out_idx);
                w.bytes(body.as_slice());
            }
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    async fn rop_create_message(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let in_idx = r.u8()?;
        let out_idx = r.u8()?;
        let _cpid = r.u16()?;
        let fid = StoreId::read(r)?;
        let associated = r.u8()? != 0;
        let rop = id::CREATE_MESSAGE;
        if self.handle_at(hs, in_idx).is_none() {
            fail(w, rop, out_idx, EC_NULL_OBJECT);
            return Ok(());
        }
        let Some(folder) = env.folder_row(fid).await.filter(|f| env.folders.get(*f).is_some()) else {
            fail(w, rop, out_idx, EC_NOT_FOUND);
            return Ok(());
        };
        if !env.folder_allows(folder, sd::WRITE_BODY, true) {
            fail(w, rop, out_idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        // Lab: a message cannot be created in a search folder (ecSearchFolder).
        if env.folders.search(folder).is_some() {
            fail(w, rop, out_idx, crate::search::EC_SEARCH_FOLDER);
            return Ok(());
        }
        if !associated && !env.public && matches!(env.store().check_storage_shutoff(env.account()).await, Err(ex_store::Error::QuotaExceeded(_))) {
            fail(w, rop, out_idx, EC_SHUTOFF_QUOTA_EXCEEDED);
            return Ok(());
        }
        let class = default_class_for(&env.folders.get(folder).map(|f| f.folder_class.clone()).unwrap_or_default());
        // GUID when the message is created; both are kept when it is saved. Outlook reads the search key before sending and
        // the creation time when saving a new appointment (ecNotFound fails them: "object could not be found", 0x8000FFFF).
        let mut pending = PropMap::new();
        pending.insert(0x3007, PropValue::SysTime(pv::filetime(chrono::Utc::now())));
        pending.insert(0x300B, PropValue::Binary(uuid::Uuid::new_v4().as_bytes().to_vec()));
        let m = MsgObj {
            folder,
            item: None,
            class: class.to_owned(),
            associated,
            pending,
            deleted: Vec::new(),
            recips: Vec::new(),
            recips_dirty: false,
            atts: Vec::new(),
            atts_dirty: false,
            next_attach: 0,
            read_only: false, ro_mode: false,
            scrubbed: false, import: None,
            embedded_of: None,
            embedded: Default::default(), recip_cols: Vec::new(),
        };
        match self.put_output(hs, out_idx, Obj::Message(Box::new(m))) {
            Ok(_) => {
                ok(w, rop, out_idx);
                // HasMessageId: ids are assigned by the store when the message is first saved.
                w.u8(0);
            }
            Err(code) => fail(w, rop, out_idx, code),
        }
        Ok(())
    }

    async fn rop_save_changes(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let resp_idx = r.u8()?;
        let in_idx = r.u8()?;
        let flags = r.u8()?;
        let rop = id::SAVE_CHANGES_MESSAGE;
        let Some(h) = self.handle_at(hs, in_idx).filter(|h| matches!(self.objects.get(h), Some(Obj::Message(_)))) else {
            fail(w, rop, resp_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        match self.save_message(env, h, flags & SAVE_FORCE != 0).await {
            Ok(item_id) => {
                ok(w, rop, resp_idx);
                w.u8(in_idx);
                // The message's id; one the client imported keeps the id its SourceKey names.
                env.item_mid(item_id).await.write(w);
            }
            Err(code) => fail(w, rop, resp_idx, code),
        }
        Ok(())
    }

    /// Writes the edits of an open message to the store. Returns the item row.
    pub(crate) async fn save_message(&mut self, env: &Env, h: u32, _force: bool) -> Result<i64, u32> {
        let Some(Obj::Message(mut m)) = self.objects.remove(&h) else { return Err(EC_NULL_OBJECT) };
        if let Some((parent, num)) = m.embedded_of {
            // An embedded message is saved with the message it belongs to: its properties wait in the parent.
            let class = text_of(m.pending.get(&0x001A)).unwrap_or_default();
            let exception = class.starts_with("IPM.OLE.CLASS.") || m.item.as_ref().is_some_and(|v| v.item.item_class.starts_with("IPM.OLE.CLASS."));
            let of_series = matches!(self.objects.get(&parent), Some(Obj::Message(p)) if pim::kind_of(&text_of(p.pending.get(&0x001A)).unwrap_or_else(|| p.class.clone())) == Some(pim::Kind::Appointment));
            let res = if m.read_only {
                Err(EC_ACCESS_DENIED)
            } else if !exception && !of_series {
                // The attached message of a mail: the part the parent carries is made of it.
                if m.is_dirty() {
                    let previous = match self.objects.get(&parent) {
                        Some(Obj::Message(p)) => p.atts.iter().find(|(n, _, _)| *n == num).map(|(_, a, _)| a.data.clone()).filter(|d| !d.is_empty()),
                        _ => None,
                    };
                    let doc = previous.as_deref().map(|raw| MimeDoc::parse_as(raw, &m.class)).unwrap_or_default();
                    let atts = m.atts.iter().map(|(_, a, _)| a.clone()).collect();
                    let raw = crate::embedded::build(env, doc, previous.as_deref(), &m.pending, Some(&m.recips), Some(atts)).await;
                    if let Some(Obj::Message(p)) = self.objects.get_mut(&parent) {
                        if let Some((_, a, _)) = p.atts.iter_mut().find(|(n, _, _)| *n == num) {
                            a.data = raw;
                            a.content_type = "message/rfc822".into();
                        }
                        p.atts_dirty = true;
                    }
                }
                Ok(0)
            } else {
                if let Some(Obj::Message(p)) = self.objects.get_mut(&parent) {
                    let saved = p.embedded.entry(num).or_default();
                    for id in std::mem::take(&mut m.deleted) {
                        saved.remove(&id);
                    }
                    for (id, v) in &m.pending {
                        saved.insert(*id, v.clone());
                    }
                    p.atts_dirty = true;
                }
                Ok(0)
            };
            self.objects.insert(h, Obj::Message(m));
            return res;
        }
        let mut import = m.import.clone();
        let denied = match &m.item {
            Some(v) if !env.access.full => {
                let creator = env.is_creator(v.item.id).await;
                !env.message_allows(m.folder, creator, sd::WRITE_BODY | sd::WRITE_PROPERTY | sd::WRITE_ATTRIBUTES, false)
            }
            _ => false,
        };
        let res = if m.ro_mode {
            Err(EC_ERROR)
        } else if m.read_only || denied {
            Err(EC_ACCESS_DENIED)
        } else if let Some(row) = match import.as_mut() {
            Some(info) => match self.import_conflict(env, info).await {
                Ok(server) => server,
                Err(code) => {
                    self.objects.insert(h, Obj::Message(m));
                    return Err(code);
                }
            },
            None => None,
        } {
            // The handle holds the server's message from here on.
            if let Ok(server) = load_message(env, m.folder, row).await {
                *m = server;
            }
            m.import = None;
            import = None;
            Ok(row)
        } else if !m.is_dirty() {
            m.item.as_ref().map(|v| v.item.id).ok_or(EC_ERROR)
        } else {
            save_inner(env, &mut m).await
        };
        if res.is_ok() {
            m.import = None;
        }
        self.objects.insert(h, Obj::Message(m));
        if let (Ok(item_id), Some(info)) = (&res, import) {
            self.after_import_save(env, &info, *item_id).await;
        }
        res
    }

    async fn rop_modify_recipients(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let ncols = r.u16()? as usize;
        r.check_count(ncols, 4)?;
        let mut cols = Vec::with_capacity(ncols.min(256));
        for _ in 0..ncols {
            cols.push(PropTag(r.u32()?));
        }
        let nrows = r.u16()? as usize;
        r.check_count(nrows, 7)?;
        let mut rows: Vec<(u32, u8, Option<RecipRow>)> = Vec::with_capacity(nrows.min(MAX_RECIPIENTS));
        for _ in 0..nrows {
            let row_id = r.u32()?;
            let rtype = r.u8()?;
            let size = r.u16()? as usize;
            let mut sub = r.sub(size)?;
            let parsed = if size == 0 { None } else { parse_recipient_row(&mut sub, &cols, env.cpid).ok() };
            rows.push((row_id, rtype, parsed));
        }
        let rop = id::MODIFY_RECIPIENTS;
        if self.msg_at(hs, idx).is_none() {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        // Resolve directory entries (X500 DN) to SMTP addresses before touching the message.
        let mut resolved: Vec<(u32, u8, Option<Recip>)> = Vec::with_capacity(rows.len());
        for (row_id, rtype, row) in rows {
            let rc = match row {
                None => None,
                Some(mut row) => {
                    if row.email.is_empty() {
                        row.email = str_prop(&row.props, 0x39FE, env.cpid).unwrap_or_default();
                    }
                    if row.email.is_empty() && row.addr_type.as_deref().is_none_or(|t| t.eq_ignore_ascii_case("SMTP")) {
                        row.email = str_prop(&row.props, 0x3003, env.cpid).unwrap_or_default();
                    }
                    if row.email.is_empty()
                        && let Some(dn) = row.x500.clone().or_else(|| str_prop(&row.props, 0x3003, env.cpid))
                        && let Some((name, email)) = resolve_dn(env, &dn).await
                    {
                        row.email = email;
                        if row.name.is_empty() {
                            row.name = name;
                        }
                    }
                    // The recipient keeps what the client wrote, the row header's values included, as Exchange stores
                    // them (RecipientTranslator.TranslateRecipientRow): an Exchange (EX) recipient stays one, with its
                    // address book entry ID, and reads back as the client wrote it.
                    // The row header's values come first and the client's columns after them, so a column wins.
                    row.props.retain(|k, _| !matches!(*k, 0x3001 | 0x0C15 | 0x3000));
                    let mut head = PropMap::new();
                    head.insert(0x3A40, PropValue::Bool(row.flags & 0x0100 == 0)); // SendRichInfo
                    if !row.name.is_empty() && row.flags & 0x0040 != 0 {
                        head.insert(0x3A20, PropValue::Unicode(row.name.clone())); // TransmitSameAsDisplayName
                    }
                    if let Some(n) = row.simple_name.take() {
                        head.insert(0x39FF, PropValue::Unicode(n));
                    }
                    if let Some(n) = row.transmittable_name.take() {
                        head.insert(0x3A20, PropValue::Unicode(n));
                    }
                    if let Some(d) = row.display_type {
                        // DisplayType: a distribution list, agent or remote mail user keeps its own, others are 0.
                        head.insert(0x3900, PropValue::I32(if matches!(d, 1 | 3 | 6) { i32::from(d) } else { 0 }));
                    }
                    if let Some(dn) = row.x500.take() {
                        head.insert(0x3003, PropValue::Unicode(dn));
                    }
                    let addr_type = row.addr_type.take();
                    // Responsibility: the client's flag, or an address type this server routes.
                    let routed = addr_type.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("EX") || t.eq_ignore_ascii_case("SMTP"));
                    if row.flags & 0x0080 != 0 || routed {
                        head.insert(0x0E0F, PropValue::Bool(true));
                    }
                    if let Some(t) = addr_type {
                        head.insert(0x3002, PropValue::Unicode(t));
                    }
                    for (k, v) in head {
                        row.props.entry(k).or_insert(v);
                    }
                    Some(Recip { row_id, rtype, name: row.name, email: row.email, extra: row.props })
                }
            };
            resolved.push((row_id, rtype, rc));
        }
        let Some((_, m)) = self.msg_at(hs, idx) else { return Ok(()) };
        if m.read_only {
            fail(w, rop, idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        // Exchange (RecipientTranslator.VerifyNewExtraPropertyTags): the columns may grow, never shrink or change.
        if cols.len() < m.recip_cols.len() || cols[..m.recip_cols.len()] != m.recip_cols[..] {
            fail(w, rop, idx, ec::RPC_FORMAT);
            return Ok(());
        }
        for (row_id, _, rc) in resolved {
            m.recips.retain(|x| x.row_id != row_id);
            if let Some(rc) = rc {
                if m.recips.len() >= MAX_RECIPIENTS {
                    fail(w, rop, idx, ec::OUT_OF_MEMORY);
                    return Ok(());
                }
                m.recips.push(rc);
            }
        }
        m.recips.sort_by_key(|x| x.row_id);
        m.recips_dirty = true;
        m.recip_cols = cols;
        ok(w, rop, idx);
        Ok(())
    }

    fn rop_read_recipients(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let first = r.u32()?;
        let _reserved = r.u16()?;
        let rop = id::READ_RECIPIENTS;
        let room = self.room_after(r).saturating_sub(7);
        let Some((_, m)) = self.msg_at(hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let mut body = Writer::new();
        let mut count = 0u8;
        for rc in m.recips.iter().filter(|x| x.row_id >= first) {
            let mut one = Writer::new();
            one.u32(rc.row_id).u8(rc.rtype).u16(env.cpid as u16).u16(0);
            write_recipient_row(&mut one, rc, &m.recip_cols, env.cpid);
            if count == 255 || (count > 0 && body.len() + one.len() > room) {
                break;
            }
            body.bytes(one.as_slice());
            count += 1;
        }
        ok(w, rop, idx);
        w.u8(count).bytes(body.as_slice());
        Ok(())
    }

    // DeferredErrors (`MapiAccessor.SetReadFlag`), so what `MapiMessage.SetReadFlag` refuses is not reported. Its
    // `hasChanged` compares flags read before the deferred call is made: the lab answers 0 in every case.
    async fn rop_set_message_read_flag(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let resp_idx = r.u8()?;
        let in_idx = r.u8()?;
        let flags = r.u8()?;
        // A public logon names the message's long-term id as well.
        if env.public {
            r.skip(24)?;
        }
        let rop = id::SET_MESSAGE_READ_FLAG;
        let Some((_, m)) = self.msg_at(hs, in_idx) else {
            fail(w, rop, resp_idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if flags & !read_flag::MESSAGE_FLAGS_SUPPORTED != 0 {
            fail(w, rop, resp_idx, ec::NOT_SUPPORTED);
            return Ok(());
        }
        // An embedded message has no read state or receipts of its own here.
        let plan = read_flag::plan(flags).ok().filter(|_| m.embedded_of.is_none());
        let Some(plan) = plan else {
            ok(w, rop, resp_idx);
            w.u8(0);
            return Ok(());
        };
        let Some(item) = m.item.as_ref().map(|v| v.item.id) else {
            // A new message: only its read state is set, and the save stores it (`Message.SetIsRead`).
            if let Some(read) = plan.read {
                m.pending.insert(0x0E69, PropValue::Bool(read));
                if let Some(PropValue::I32(f)) = m.pending.get_mut(&0x0E07) {
                    *f = if read { *f | MSGFLAG_READ } else { *f & !MSGFLAG_READ };
                }
            }
            ok(w, rop, resp_idx);
            w.u8(0);
            return Ok(());
        };
        match set_stored_read_flag(env, item, &plan).await {
            Ok(it) => {
                if let Some(Obj::Message(m)) = self.handle_at(hs, in_idx).and_then(|h| self.objects.get_mut(&h))
                    && let Some(v) = m.item.as_mut()
                {
                    v.item = it;
                }
                ok(w, rop, resp_idx);
                w.u8(0);
            }
            Err(code) => fail(w, rop, resp_idx, code),
        }
        Ok(())
    }

    /// RopSetMessageFlags: MessageId, Flags, FlagsMask.
    async fn rop_set_message_flags(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let rop = id::SET_MESSAGE_FLAGS;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let mid = StoreId::read(r)?;
        let flags = r.u32()?;
        let mask = r.u32()?;
        let Some(folder) = self.folder_at(env, hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        if mask & !(MSGFLAG_UNSENT as u32) != 0 {
            fail(w, rop, idx, ec::INVALID_PARAMETER);
            return Ok(());
        }
        let Some(row) = env.item_row(mid).await else {
            fail(w, rop, idx, EC_NOT_FOUND);
            return Ok(());
        };
        let Ok(it) = env.store().item(env.account(), row).await else {
            fail(w, rop, idx, EC_NOT_FOUND);
            return Ok(());
        };
        if it.folder_id != folder {
            fail(w, rop, idx, EC_NOT_FOUND);
            return Ok(());
        }
        let creator = env.is_creator(row).await;
        if !env.message_allows(folder, creator, sd::WRITE_PROPERTY, true) {
            fail(w, rop, idx, EC_ACCESS_DENIED);
            return Ok(());
        }
        let unsent = mask & flags != 0;
        let want = if unsent { it.flags.with(Flags::DRAFT) } else { it.flags.without(Flags::DRAFT) };
        if want != it.flags && env.store().set_flags(env.account(), row, want, None).await.is_err() {
            fail(w, rop, idx, EC_ERROR);
            return Ok(());
        }
        ok(w, rop, idx);
        Ok(())
    }

    async fn rop_message_status(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let mid = StoreId::read(r)?;
        let (flags, mask) = if rop == id::SET_MESSAGE_STATUS { (r.u32()?, r.u32()?) } else { (0, 0) };
        let Some(folder) = self.folder_at(env, hs, idx) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let Some(item) = env.item_row(mid).await else {
            fail(w, rop, idx, EC_NOT_FOUND);
            return Ok(());
        };
        let Ok(it) = env.store().item(env.account(), item).await else {
            fail(w, rop, idx, EC_NOT_FOUND);
            return Ok(());
        };
        if it.folder_id != folder {
            fail(w, rop, idx, EC_NOT_FOUND);
            return Ok(());
        }
        let overlay = env.store().item_overlay(env.account(), item).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
        // PR_MSG_STATUS (0x0E17) is a plain stored value.
        let old = match overlay.get(&0x0E17) {
            Some(PropValue::I32(n)) => *n as u32,
            _ => 0,
        };
        let new = if rop == id::SET_MESSAGE_STATUS { (old & !mask) | (flags & mask) } else { old };
        if new != old {
            let blob = pv::to_blob(0x0E17, &PropValue::I32(new as i32));
            if env.store().set_item_overlay(env.account(), item, &[blob], &[]).await.is_err() {
                fail(w, rop, idx, EC_ERROR);
                return Ok(());
            }
        }
        ok(w, rop, idx);
        // SetMessageStatus answers with the previous status.
        w.u32(old);
        Ok(())
    }

    /// RopAbortSubmit: FolderId, MessageId.
    // exmail hands a submitted message to the queue at once
    // and never stores that flag, so a message that exists is never "in queue".
    async fn rop_abort_submit(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let mut peek = r.clone();
        let (_, _, _, message) = (peek.u8()?, peek.u8()?, StoreId::read(&mut peek)?, StoreId::read(&mut peek)?);
        let done = self.abort_submit_inner(env, r, hs, w).await;
        self.unlock_after_abort(env, message).await;
        done
    }

    async fn abort_submit_inner(&mut self, env: &Env, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        const EC_NOT_IN_QUEUE: u32 = 0x8004_0601;
        let rop = id::ABORT_SUBMIT;
        let _logon = r.u8()?;
        let idx = r.u8()?;
        let folder = StoreId::read(r)?;
        let message = StoreId::read(r)?;
        if self.handle_at(hs, idx).is_none() {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        }
        let Some(fid) = env.folder_row(folder).await else {
            fail(w, rop, idx, EC_NOT_IN_QUEUE);
            return Ok(());
        };
        if self.items_in(env, fid, &[message]).await.is_empty() {
            fail(w, rop, idx, EC_NOT_FOUND);
            return Ok(());
        }
        fail(w, rop, idx, EC_NOT_IN_QUEUE);
        Ok(())
    }

    async fn rop_submit(&mut self, env: &Env, rop: u8, r: &mut Reader<'_>, hs: &mut [u32], w: &mut Writer) -> WireResult<()> {
        let _logon = r.u8()?;
        let idx = r.u8()?;
        if rop == id::SUBMIT_MESSAGE {
            let _flags = r.u8()?;
        }
        let Some(h) = self.handle_at(hs, idx).filter(|h| matches!(self.objects.get(h), Some(Obj::Message(_)))) else {
            fail(w, rop, idx, EC_NULL_OBJECT);
            return Ok(());
        };
        let submitted = chrono::Utc::now();
        if rop == id::TRANSPORT_SEND
            && let Some(Obj::Message(m)) = self.objects.get_mut(&h)
        {
            m.pending.insert(0x0E01, PropValue::Bool(true));
        }
        match self.submit(env, h, submitted, rop == id::SUBMIT_MESSAGE).await {
            Ok(before_delete) if rop == id::TRANSPORT_SEND => {
                let props = match before_delete {
                    Some(p) => p,
                    None => self.transport_send_props(env, h, submitted).await,
                };
                ok(w, rop, idx);
                // NoPropertiesReturned, then the count and the tagged values.
                w.u8(u8::from(props.is_empty()));
                if !props.is_empty() {
                    w.u16(props.len() as u16);
                    for (tag, v) in &props {
                        v.write_tagged(w, tag.id(), Style::Rop);
                    }
                }
            }
            Ok(_) => ok(w, rop, idx),
            Err(code) => fail(w, rop, idx, code),
        }
        Ok(())
    }

    /// What TransportSend hands back: the sender and sent-representing identity the store stamped on the message and
    /// the submit time (the lab answers these seven, in this order).
    async fn transport_send_props(&mut self, env: &Env, h: u32, submitted: chrono::DateTime<chrono::Utc>) -> Vec<(PropTag, PropValue)> {
        let tags = [
            PropTag::new(0x0C1A, pt::UNICODE),
            PropTag::new(0x0C19, pt::BINARY),
            PropTag::new(0x0C1D, pt::BINARY),
            PropTag::new(0x0042, pt::UNICODE),
            PropTag::new(0x0041, pt::BINARY),
            PropTag::new(0x003B, pt::BINARY),
        ];
        // The message may be gone (DeleteAfterSubmit): then only the submit time.
        let vals = if matches!(self.objects.get(&h), Some(Obj::Message(m)) if m.item.is_some()) {
            self.read_values(env, crate::rop_prop::Target::Message(h), &tags).await
        } else {
            vec![None; tags.len()]
        };
        let mut out: Vec<(PropTag, PropValue)> = tags.into_iter().zip(vals).filter_map(|(t, v)| v.map(|v| (t, v))).collect();
        // The lab: a sender of the organisation is named by its address book entry id and `EX:` search key, the DN in
        // upper case. Outlook keeps them beside the EX address it wrote itself; a one-off SMTP entry id there does not
        // resolve in the address book, and the From line of its Sent Items copy shows the DN.
        for (t, v) in &mut out {
            let PropValue::Binary(b) = v else { continue };
            let addr = match t.id() {
                0x0C19 | 0x0041 => pv::parse_one_off(b).map(|(_, _, a)| a),
                0x0C1D | 0x003B => b.strip_prefix(b"SMTP:").and_then(|k| k.strip_suffix(&[0])).map(|k| String::from_utf8_lossy(k).into_owned()),
                _ => None,
            };
            let Some(dn) = (match addr {
                Some(a) => internal_dn(env, &a).await,
                None => None,
            }) else {
                continue;
            };
            let dn = dn.to_ascii_uppercase();
            *b = if matches!(t.id(), 0x0C19 | 0x0041) { crate::ids::address_book_entry_id(&dn) } else { [b"EX:", dn.as_bytes(), b"\0"].concat() };
        }
        // PR_PROVIDER_SUBMIT_TIME.
        out.push((PropTag::new(0x0048, pt::SYSTIME), PropValue::SysTime(pv::filetime(submitted))));
        out
    }

    /// The MIME of a disposition report a client submits (a read receipt Outlook answers itself).
    async fn report_mime(&mut self, env: &Env, h: u32, account: &ex_store::Account, class: &str) -> (Vec<u8>, Vec<ex_store::PropBlob>) {
        let recips = match self.objects.get(&h) {
            Some(Obj::Message(m)) => m.recips.iter().filter(|r| !r.email.is_empty()).map(|r| (r.name.clone(), r.email.clone())).collect(),
            _ => Vec::new(),
        };
        let text = |id| PropTag::new(id, pt::UNICODE);
        let bin = |id| PropTag::new(id, pt::BINARY);
        let time = |id| PropTag::new(id, pt::SYSTIME);
        let tags = [text(0x0037), text(0x0070), text(0x0049), text(0x0E1D), time(0x004E), time(0x0032), bin(0x0071), text(0x1042), text(0x1039), text(0x1046), bin(0x0025), text(0x1000)];
        let v = self.read_values(env, crate::rop_prop::Target::Message(h), &tags).await;
        let s = |i: usize| text_of(v[i].as_ref()).filter(|s| !s.is_empty());
        let t = |i: usize| match v[i] {
            Some(PropValue::SysTime(ft)) => pv::from_filetime(ft),
            _ => None,
        };
        let b = |i: usize| match &v[i] {
            Some(PropValue::Binary(b)) if !b.is_empty() => Some(b.clone()),
            _ => None,
        };
        let report = ex_smtp::receipts::Report {
            reader_name: account.display_name.clone(),
            reader_addr: account.primary_address.clone(),
            to: recips,
            not_read: class.to_ascii_uppercase().ends_with(".IPNNRN"),
            subject: s(0).unwrap_or_default(),
            topic: s(2).or_else(|| s(1)).or_else(|| s(3)).unwrap_or_default(),
            original_subject: s(2).or_else(|| s(3)).unwrap_or_default(),
            sent: t(4),
            reported: t(5),
            thread_index: b(6),
            in_reply_to: s(7),
            references: s(8),
            original_message_id: s(9),
            parent_key: b(10),
            body: s(11),
        };
        // The rest of what Outlook wrote on the report, which the delivered copy keeps (lab: the same submission).
        let kept = [time(0x0055), text(0x0072), text(0x0073), text(0x0074), text(0x0080), text(0x0081), text(0x1001), PropTag::new(0x0029, pt::BOOLEAN), PropTag::new(0x0023, pt::BOOLEAN)];
        let values = self.read_values(env, crate::rop_prop::Target::Message(h), &kept).await;
        let mut props = report.item_props();
        props.extend(kept.iter().zip(values).filter_map(|(t, v)| v.map(|v| ex_smtp::receipts::blob(t.id(), &v))));
        (ex_smtp::receipts::report_message(&report), props)
    }

    /// Saves the message, hands it to the outbound queue and files it in Sent Items (or drops it). When it drops a
    /// message (DeleteAfterSubmit) it returns what TransportSend answers, read before the message goes.
    async fn submit(&mut self, env: &Env, h: u32, submitted: chrono::DateTime<chrono::Utc>, may_defer: bool) -> Result<Option<Vec<(PropTag, PropValue)>>, u32> {
        // A delegate needs SendAs or SendOnBehalf on the mailbox (ecSendAsDenied).
        if !env.access.full && !env.access.send_as && !env.access.send_on_behalf {
            return Err(EC_SEND_AS_DENIED);
        }
        if let Err(ex_store::Error::QuotaExceeded(_)) = env.store().check_send_quota(env.account()).await {
            return Err(EC_QUOTA_EXCEEDED);
        }
        // The calendar item as stored before this save: the organizer's update needs the old meeting.
        let before_item = match self.objects.get(&h) {
            Some(Obj::Message(m)) => m.item.as_ref().filter(|v| pim::kind_of(&v.item.item_class) == Some(pim::Kind::Appointment) && v.item.blob.is_none()).map(|v| v.item.clone()),
            _ => None,
        };
        let before = match before_item {
            Some(it) => {
                let modified = env.store().item_times(env.account(), it.id).await.ok().map(|t| t.modified);
                Some(meetmsg::calendar_of(&it, modified))
            }
            None => None,
        };
        let item_id = self.save_message(env, h, true).await?;
        // Meetings: the organizer's and the attendee's flows of Exchange (see `meetmsg`).
        let (class, recips, body, subject) = match self.objects.get_mut(&h) {
            Some(Obj::Message(m)) => {
                let body = match m.item.as_mut() {
                    Some(v) => v.doc(env).await.and_then(|d| d.text.clone()),
                    None => None,
                };
                (m.class.clone(), m.recips.clone(), body, m.item.as_ref().map(|v| v.item.subject.clone()).unwrap_or_default())
            }
            _ => return Err(EC_NULL_OBJECT),
        };
        let appointment = pim::kind_of(&class) == Some(pim::Kind::Appointment);
        let meeting = meetmsg::submission_of(&class);
        if (appointment && recips.iter().any(|r| !r.email.is_empty())) || meeting.is_some() {
            return self.submit_meeting(env, h, item_id, meeting, before, recips, body, subject).await.map(|()| None);
        }
        let (recipients, delete_after) = match self.objects.get(&h) {
            Some(Obj::Message(m)) => {
                let mut v: Vec<String> = m.recips.iter().map(|r| r.email.clone()).filter(|e| !e.is_empty()).collect();
                v.sort_unstable();
                v.dedup();
                let del = match m.item.as_ref().and_then(|i| i.overlay.get(&0x0E01)) {
                    Some(PropValue::Bool(b)) => *b,
                    _ => false,
                };
                (v, del)
            }
            _ => return Err(EC_NULL_OBJECT),
        };
        if recipients.is_empty() {
            return Err(EC_NO_RECIPIENTS);
        }
        // The
        // recipient table (Bcc included) and the delete-after-submit request are kept with it.
        let deferred = match self.objects.get(&h) {
            Some(Obj::Message(m)) if may_defer => match m.item.as_ref().and_then(|i| i.overlay.get(&0x3FEF)) {
                Some(PropValue::SysTime(ft)) => pv::from_filetime(*ft).filter(|t| *t > submitted),
                _ => None,
            },
            _ => None,
        };
        if let Some(t) = deferred {
            let envelope = ex_smtp::deferred::Envelope { recipients, save: !delete_after, folder: None, answers: None };
            let item = ex_smtp::deferred::hold(&env.state, env.account(), item_id, t, &envelope).await.map_err(|_| EC_ERROR)?;
            if let Some(Obj::Message(m)) = self.objects.get_mut(&h) {
                m.folder = item.folder_id;
                let ov = env.store().item_overlay(env.account(), item.id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
                m.item = Some(ItemView::new(item, ov));
            }
            return Ok(None);
        }
        let item = env.store().item(env.account(), item_id).await.map_err(|_| EC_NOT_FOUND)?;
        let raw = env.store().item_content(&item).await.map_err(|_| EC_ERROR)?;
        let account = env.account_record().await.ok_or(EC_ERROR)?;
        // A report the client submitted (ObjectClass.IsMdn) is converted
        // from its properties, not from the message file.
        let (raw, report_props) = match ex_smtp::receipts::is_mdn_class(&class) {
            true => self.report_mime(env, h, &account, &class).await,
            false => (raw, Vec::new()),
        };
        // The voting reply of a moderator carries PidLidVerbResponse and PidTagReportTag to the arbitration
        // mailbox in the TNEF of the submission (`SubmissionItemBase.CopyContentTo`); here they travel in process.
        let vote = {
            let ov = env.store().item_overlay(env.account(), item_id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
            let response = env.named.id_of(&crate::named_defs::LID_VERB_RESPONSE).and_then(|id| match ov.get(&id) {
                Some(PropValue::Unicode(s)) if !s.is_empty() => Some(s.clone()),
                _ => None,
            });
            response.map(|response| ex_smtp::Vote { response, report_tag: if let Some(PropValue::Binary(b)) = ov.get(&0x0031) { b.clone() } else { Vec::new() } })
        };
        let sent = match report_props.is_empty() {
            true => ex_smtp::submit_vote(&env.state, &account, &raw, &recipients, vote).await,
            false => {
                let forwarding = ex_smtp::Forwarding { item_props: report_props, ..Default::default() };
                ex_smtp::submit_with_history(&env.state, &account, &raw, &recipients, Vec::new(), forwarding).await
            }
        }
        .map_err(|e| {
            tracing::info!(error = ?e, "MAPI submit refused");
            match e {
                ex_smtp::SubmitError::SendAsDenied => EC_SEND_AS_DENIED,
                ex_smtp::SubmitError::NoRecipients => EC_NO_RECIPIENTS,
                ex_smtp::SubmitError::MessageTooLarge => EC_MAX_SUBMISSION_EXCEEDED,
                ex_smtp::SubmitError::InvalidRecipient(_) => ec::INVALID_PARAMETER,
                _ => EC_ERROR,
            }
        })?;
        let store = env.store();
        let sent_folder = env.folders.role(ex_store::FolderRole::SentItems);
        if delete_after {
            // The sender identity the answer reports is the one of the message as sent: record that first.
            let flags = item.flags.without(Flags::DRAFT).with(Flags::SEEN);
            let up = MessageUpdate { raw: Some(sent), flags: Some(flags), sent_at: Some(chrono::Utc::now()), overlay_delete: vec![0x0E07], ..Default::default() };
            if let Ok(item) = store.update_message(env.account(), item_id, up).await
                && let Some(Obj::Message(m)) = self.objects.get_mut(&h)
            {
                let ov = store.item_overlay(env.account(), item.id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
                m.item = Some(ItemView::new(item, ov));
                m.pending.clear();
            }
            let props = self.transport_send_props(env, h, submitted).await;
            let _ = store.purge_item(env.account(), item_id).await;
            return Ok(Some(props));
        }
        let mut item = item;
        if let Some(sf) = sent_folder
            && item.folder_id != sf
        {
            item = store.move_item(env.account(), item_id, sf).await.map_err(|_| EC_ERROR)?;
        }
        let flags = item.flags.without(Flags::DRAFT).with(Flags::SEEN);
        let up = MessageUpdate { raw: Some(sent), flags: Some(flags), sent_at: Some(chrono::Utc::now()), overlay_delete: vec![0x0E07], ..Default::default() };
        let item = store.update_message(env.account(), item_id, up).await.map_err(|_| EC_ERROR)?;
        if let Some(Obj::Message(m)) = self.objects.get_mut(&h) {
            m.folder = item.folder_id;
            let ov = store.item_overlay(env.account(), item.id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
            m.item = Some(ItemView::new(item, ov));
            m.read_only = true;
        }
        Ok(None)
    }

    /// Submission of a meeting message or of a calendar item with attendees.
    #[allow(clippy::too_many_arguments)]
    async fn submit_meeting(&mut self, env: &Env, h: u32, item_id: i64, kind: Option<meetmsg::Submission>, before: Option<ex_pim::CalendarItem>, recips: Vec<Recip>, body: Option<String>, subject: String) -> Result<(), u32> {
        use meetmsg::Failure;
        let fail_code = |f: Failure| match f {
            Failure::NoRecipients => EC_NO_RECIPIENTS,
            Failure::Invalid => ec::INVALID_PARAMETER,
            Failure::Failed => EC_ERROR,
        };
        let store = env.store();
        let host = ex_smtp::assist::host(&env.state).await.map_err(|_| EC_ERROR)?;
        let mailbox = ex_assist::Host::mailbox(&host, env.account()).ok_or(EC_ERROR)?;
        let item = store.item(env.account(), item_id).await.map_err(|_| EC_NOT_FOUND)?;
        let Some(kind) = kind else {
            // A calendar item with attendees: the organizer sends the meeting; the item stays in the calendar.
            let modified = store.item_times(env.account(), item.id).await.ok().map(|t| t.modified);
            let (updated, outbox) = meetmsg::submit_appointment(&mailbox, before.as_ref(), meetmsg::calendar_of(&item, modified), &recips).map_err(fail_code)?;
            let item = ex_assist::calendar::save(store, env.account(), &item, &updated).await.map_err(|_| EC_ERROR)?;
            outbox.send(&host, &mailbox, env.access.user).await.map_err(|e| {
                tracing::info!(error = %e, "MAPI meeting send failed");
                EC_ERROR
            })?;
            if let Some(Obj::Message(m)) = self.objects.get_mut(&h) {
                let ov = store.item_overlay(env.account(), item.id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
                m.item = Some(ItemView::new(item, ov));
            }
            return Ok(());
        };
        let overlay = match self.objects.get(&h) {
            Some(Obj::Message(m)) => m.item.as_ref().map(|v| v.overlay.clone()).unwrap_or_default(),
            _ => return Err(EC_NULL_OBJECT),
        };
        let doc = match self.objects.get_mut(&h) {
            Some(Obj::Message(m)) => match m.item.as_mut() {
                Some(v) => v.doc(env).await,
                None => None,
            },
            _ => None,
        };
        let msg = meetmsg::Message { subject: &subject, body, doc, recips: &recips, props: &overlay };
        let sent_info = meetmsg::submit_meeting(env, &host, &mailbox, kind, &msg).await.map_err(fail_code)?;
        let delete_after = matches!(overlay.get(&0x0E01), Some(PropValue::Bool(true)));
        if delete_after {
            let _ = store.purge_item(env.account(), item_id).await;
            return Ok(());
        }
        let mut item = item;
        if let Some(sf) = env.folders.role(ex_store::FolderRole::SentItems)
            && item.folder_id != sf
        {
            item = store.move_item(env.account(), item_id, sf).await.map_err(|_| EC_ERROR)?;
        }
        let mut props = if item.props.is_object() { item.props.clone() } else { serde_json::json!({}) };
        props[ex_assist::meeting::KEY] = serde_json::to_value(&sent_info.info).unwrap_or(serde_json::Value::Null);
        let flags = item.flags.without(Flags::DRAFT).with(Flags::SEEN);
        let up = MessageUpdate { flags: Some(flags), props: Some(props), sent_at: Some(chrono::Utc::now()), overlay_delete: vec![0x0E07], ..Default::default() };
        let item = store.update_message(env.account(), item_id, up).await.map_err(|_| EC_ERROR)?;
        if let Some(Obj::Message(m)) = self.objects.get_mut(&h) {
            m.folder = item.folder_id;
            let ov = store.item_overlay(env.account(), item.id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
            m.item = Some(ItemView::new(item, ov));
            m.read_only = true;
        }
        Ok(())
    }
}

// ---- loading and saving ---------------------------------------------------------------------------------------

/// PidTagRecipientFlags of the organizer's row (`RecipientFlags.Sendable | RecipientFlags.Organizer`).
const ORGANIZER_RECIPIENT_FLAGS: i32 = 0x1 | 0x2;

/// The recipient table of a calendar item: a meeting's organizer, then its attendees (required as To, optional as Cc,
/// resources as Bcc).
pub(crate) fn attendee_recips(c: &ex_pim::CalendarItem) -> Vec<Recip> {
    use ex_pim::{AttendeeKind, ResponseStatus};
    let organizer = c.organizer.as_ref().filter(|o| c.eas_meeting_status() != 0 && !o.email.is_empty());
    let first = organizer.map(|o| Recip {
        extra: PropMap::from([(0x5FFD, PropValue::I32(ORGANIZER_RECIPIENT_FLAGS))]),
        row_id: 0,
        rtype: RCPT_TO,
        name: if o.name.is_empty() { o.email.clone() } else { o.name.clone() },
        email: o.email.clone(),
    });
    let rest = c
        .attendees
        .iter()
        .filter(|a| a.response != ResponseStatus::Organizer && !a.email.is_empty() && organizer.is_none_or(|o| !o.email.eq_ignore_ascii_case(&a.email)))
        .map(|a| Recip {
            extra: attendee_track_props(c, a),
            row_id: 0,
            rtype: match a.kind {
                AttendeeKind::Required => RCPT_TO,
                AttendeeKind::Optional => RCPT_CC,
                AttendeeKind::Resource => RCPT_BCC,
            },
            name: a.name.clone(),
            email: a.email.clone(),
        });
    first.into_iter().chain(rest).enumerate().map(|(i, r)| Recip { row_id: i as u32, ..r }).collect()
}

/// The tracking properties of an attendee's recipient row on the organizer's item: PidTagRecipientTrackStatus (the
/// response type), its time (the reply time) and the proposed new time of a counter proposal.
fn attendee_track_props(c: &ex_pim::CalendarItem, a: &ex_pim::Attendee) -> PropMap {
    let mut m = PropMap::new();
    // An attendee that has not answered keeps the default (0): the property is only set by a response.
    if !matches!(a.response, ex_pim::ResponseStatus::Unknown | ex_pim::ResponseStatus::NotResponded) {
        m.insert(0x5FFF, PropValue::I32(a.response.eas() as i32));
    }
    if let Some(d) = c.attendee_details.iter().find(|d| d.email.eq_ignore_ascii_case(&a.email)) {
        if let Some(t) = d.reply_time {
            m.insert(0x5FFB, PropValue::SysTime(pv::filetime(t)));
        }
        if let (Some(s), Some(e)) = (d.proposed_start, d.proposed_end) {
            m.insert(0x5FE1, PropValue::Bool(true));
            m.insert(0x5FE3, PropValue::SysTime(pv::filetime(s)));
            m.insert(0x5FE4, PropValue::SysTime(pv::filetime(e)));
        }
    }
    m
}

/// Stores the recipient table of a saved calendar item as its attendees; the responses already recorded stay.
fn set_attendees(props: &mut serde_json::Value, recips: &[Recip]) {
    use ex_pim::{Attendee, AttendeeKind, ResponseStatus};
    let mut c = ex_pim::CalendarItem::from_props(props);
    let old = std::mem::take(&mut c.attendees);
    c.attendees = old.iter().filter(|a| a.response == ResponseStatus::Organizer).cloned().collect();
    for r in recips.iter().filter(|r| !r.email.is_empty()) {
        // The organizer's row is no attendee; it names the organizer of an item that does not.
        if matches!(r.extra.get(&0x5FFD), Some(PropValue::I32(f)) if f & 0x2 != 0) {
            if c.organizer.is_none() {
                c.organizer = Some(ex_pim::Person { name: r.name.clone(), email: r.email.clone() });
            }
            continue;
        }
        if c.attendees.iter().any(|a| a.email.eq_ignore_ascii_case(&r.email)) {
            continue;
        }
        let response = old.iter().find(|a| a.email.eq_ignore_ascii_case(&r.email)).map_or(ResponseStatus::NotResponded, |a| a.response);
        let kind = match r.rtype & 0x0F {
            RCPT_CC => AttendeeKind::Optional,
            RCPT_BCC => AttendeeKind::Resource,
            _ => AttendeeKind::Required,
        };
        c.attendees.push(Attendee { name: r.name.clone(), email: r.email.clone(), kind, response });
    }
    *props = c.to_props();
}

pub(crate) async fn load_message(env: &Env, folder: i64, row: i64) -> Result<MsgObj, u32> {
    let mut item = env.store().item(env.account(), row).await.map_err(|_| EC_NOT_FOUND)?;
    env.apply_read_state(&mut item).await;
    if item.folder_id != folder {
        return Err(EC_NOT_FOUND);
    }
    let overlay = env.store().item_overlay(env.account(), row).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
    let class = item.item_class.clone();
    let associated = item.flags.contains(Flags::ASSOCIATED);
    let mut view = ItemView::new(item, overlay);
    let (mut recips, mut atts) = match view.content_doc(env).await {
        Some(doc) => (view::recipients_of_item(&doc, &view.item.props), view.attachments(env, &doc).await),
        None => (Vec::new(), Vec::new()),
    };
    if view.item.blob.is_none() && pim::kind_of(&class) == Some(pim::Kind::Appointment) {
        recips = attendee_recips(&ex_pim::CalendarItem::from_props(&view.item.props));
        // Every modified occurrence of a series is an embedded-message attachment of the series.
        atts = pim::exception_attachments(&view.item.props);
        atts.extend(pim::file_attachments(&class, &view.item.props, atts.len() as u32));
    } else if view.item.blob.is_none() && matches!(pim::kind_of(&class), Some(pim::Kind::Contact | pim::Kind::Task)) {
        atts = pim::contact_photo_attachments(&class, &view.item.props);
        atts.extend(pim::file_attachments(&class, &view.item.props, atts.len() as u32));
    }
    let next_attach = atts.len() as u32;
    Ok(MsgObj { folder, item: Some(view), class, associated, pending: PropMap::new(), deleted: Vec::new(), recips, recips_dirty: false, atts, atts_dirty: false, next_attach, read_only: false, ro_mode: false, import: None, scrubbed: false, embedded_of: None, embedded: Default::default(), recip_cols: Vec::new() })
}

/// Finds a directory recipient by its legacy DN: the DN of one of its addresses, or an `x500:` proxy address (the DN
/// of the old organisation). Returns its display name and SMTP address.
// Recipient resolution of an EX address (ADRecipientSession.FindByLegacyExchangeDN, then the x500 proxy address).
pub(crate) async fn resolve_dn(env: &Env, dn: &str) -> Option<(String, String)> {
    use ex_directory::Recipient;
    if let Some(snap) = crate::dir::snapshot(&env.state).await {
        return match snap.resolve_legacy_dn(dn)? {
            Recipient::Mailbox(a) => Some((a.display_name, a.address)),
            Recipient::Group(g) => g.address.clone().map(|a| (g.display_name.clone(), a)),
            _ => None,
        };
    }
    let accounts = env.store().accounts().await.ok()?;
    accounts.into_iter().find(|a| ex_core::ids::legacy_dn(&a.primary_address).eq_ignore_ascii_case(dn)).map(|a| (a.display_name, a.primary_address))
}

/// The legacy DN of the mailbox or group of the organisation that has the SMTP address `addr`.
async fn internal_dn(env: &Env, addr: &str) -> Option<String> {
    if addr.eq_ignore_ascii_case(&env.identity.address) {
        return Some(env.identity.legacy_dn.clone());
    }
    let snap = crate::dir::snapshot(&env.state).await?;
    if let Some(a) = snap.accounts().find(|a| a.address.eq_ignore_ascii_case(addr) || a.aliases.iter().any(|al| al.eq_ignore_ascii_case(addr))) {
        return Some(ex_core::ids::legacy_dn(&a.address));
    }
    snap.groups().map(|g| crate::dir::group_address(g, &env.state)).find(|a| a.eq_ignore_ascii_case(addr)).map(|a| ex_core::ids::legacy_dn(&a))
}

pub(crate) fn text_of(v: Option<&PropValue>) -> Option<String> {
    match v? {
        PropValue::Unicode(s) => Some(s.clone()),
        PropValue::Str8(b) => Some(String::from_utf8_lossy(b).into_owned()),
        _ => None,
    }
}

pub(crate) fn int_of(v: Option<&PropValue>) -> Option<i64> {
    match v? {
        PropValue::I32(n) => Some(i64::from(*n)),
        PropValue::I16(n) => Some(i64::from(*n)),
        PropValue::I64(n) => Some(*n),
        PropValue::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

/// Which properties of a MIME message are folded into the RFC 5322 content (and so not kept in the overlay).
fn is_mime_managed(id: u16) -> bool {
    matches!(
        id,
        0x0037 | 0x0E1D | 0x003D | 0x0070 | 0x1000 | 0x1013 | 0x0C1A | 0x0C1F | 0x0C1E | 0x0C19 | 0x0C1D | 0x0042 | 0x0065 | 0x0064 | 0x0041 | 0x003B | 0x0017 | 0x0036 | 0x0029 | 0x1042
            | 0x1039 | 0x1035 | 0x0039 | 0x5D01 | 0x5D02 | 0x5D0B | 0x004F | 0x0050
    )
}

/// Properties turned into item flags (never stored as values). `PidTagLastVerbExecuted` is both: Outlook writes it with
/// `PidTagLastVerbExecutionTime` on the original of a reply/forward, and the value (102 / 103 / 104) is kept in the
/// overlay (`Store::set_last_verb`, which EWS and ActiveSync read) besides setting the Answered / Forwarded flag.
fn is_flag_prop(id: u16) -> bool {
    matches!(id, 0x0E07 | 0x0E69 | view::id::FLAG_STATUS | view::id::ICON_INDEX)
}

pub(crate) fn person_from(props: &PropMap, name_id: u16, addr_id: u16, type_id: u16) -> Option<(String, String, bool)> {
    let name = text_of(props.get(&name_id)).unwrap_or_default();
    let addr = text_of(props.get(&addr_id)).unwrap_or_default();
    if name.is_empty() && addr.is_empty() {
        return None;
    }
    let is_ex = text_of(props.get(&type_id)).is_some_and(|t| t.eq_ignore_ascii_case("EX"));
    Some((name, addr, is_ex))
}

/// The sender or the sent-representing person of a message the client wrote. An SMTP sender comes without
/// `PidTagSenderEmailAddress`: Outlook writes the name, the one-off entry id (`PidTagSentRepresentingEntryId`), the search key
/// and `PidTagSentRepresentingSmtpAddress` (a cross-store copy in a cached-mode profile sends exactly these), so the address is
/// the SMTP address property, else the one-off entry id's address.
// The store keeps the sender properties as the client wrote them (`MapiMessage.InternalSetOneProp`); the address is
// what `OneOffEntryId` / the SMTP address properties carry, not the mailbox the message is saved in.
// Dump of a cross-store copy (CreateMessage + SetProperties on the archive logon): 0x0042, 0x0041, 0x003B, 0x5D02 and no 0x0065.
pub(crate) async fn resolve_sender(env: &Env, props: &PropMap, ids: (u16, u16, u16, u16, u16)) -> Option<Person> {
    let (name_id, addr_id, type_id, smtp_id, entry_id) = ids;
    let base = person_from(props, name_id, addr_id, type_id);
    if let Some(p) = base.clone().filter(|p| !p.1.is_empty()) {
        return Some(resolve_person(env, p).await);
    }
    let name = base.map(|p| p.0).unwrap_or_default();
    if let Some(email) = text_of(props.get(&smtp_id)).filter(|s| !s.is_empty()) {
        return Some(Person { name, email });
    }
    if let Some(PropValue::Binary(b)) = props.get(&entry_id)
        && let Some((n, kind, addr)) = pv::parse_one_off(b)
        && kind.eq_ignore_ascii_case("SMTP")
        && !addr.is_empty()
    {
        return Some(Person { name: if name.is_empty() { n } else { name }, email: addr });
    }
    (!name.is_empty()).then_some(Person { name, email: String::new() })
}

pub(crate) async fn resolve_person(env: &Env, p: (String, String, bool)) -> Person {
    let (name, addr, is_ex) = p;
    if is_ex && let Some((n, e)) = resolve_dn(env, &addr).await {
        return Person { name: if name.is_empty() { n } else { name }, email: e };
    }
    Person { name, email: addr }
}

/// The addresses of PidTagReplyRecipientEntries ("Have replies sent to").
pub(crate) async fn reply_addresses(env: &Env, entries: &[u8]) -> Vec<Person> {
    let mut out = Vec::new();
    for e in pv::parse_flat_entry_list(entries) {
        let p = match (pv::parse_one_off(e), crate::dir::dn_from_entry_id(e)) {
            (Some((name, kind, addr)), _) => (name, addr, kind.eq_ignore_ascii_case("EX")),
            (None, Some(dn)) => (String::new(), dn, true),
            (None, None) => continue,
        };
        let p = resolve_person(env, p).await;
        if p.email.contains('@') {
            out.push(p);
        }
    }
    out
}

async fn save_inner(env: &Env, m: &mut MsgObj) -> Result<i64, u32> {
    let store = env.store();
    let account = env.account();
    let existing = m.item.as_ref().map(|v| v.item.clone());
    let is_new = existing.is_none();
    let associated = m.associated || existing.as_ref().is_some_and(|i| i.flags.contains(Flags::ASSOCIATED));
    let class = text_of(m.pending.get(&0x001A)).filter(|c| !c.is_empty()).unwrap_or_else(|| m.class.clone());
    let kind = if associated { None } else { pim::kind_of(&class) };
    let is_mime = !associated && kind.is_none() && existing.as_ref().is_none_or(|i| i.blob.is_some());

    let pending = m.pending.clone();
    let deleted = m.deleted.clone();
    let mut flags = existing.as_ref().map_or(Flags::default(), |i| i.flags);
    let mut keywords = existing.as_ref().map(|i| i.keywords.clone()).unwrap_or_default();
    let keywords_id = env.named.id_of(view::keywords_def());

    // Flags and categories.
    // A message a client creates starts Read and Unsent; PidTagMessageFlags below may clear either
    // (`MapiMessage.InternalSetOneProp`: the settable bits of a new message are Read, Unsent, Resend, RN, NRN).
    if is_new {
        flags = flags.with(Flags::SEEN);
        if is_mime && !associated {
            flags = flags.with(Flags::DRAFT);
        }
    }
    for id in &deleted {
        match *id {
            view::id::FLAG_STATUS => flags = flags.with_follow_up(0),
            view::id::ICON_INDEX | view::id::LAST_VERB if m.scrubbed => flags = flags.without(Flags::ANSWERED).without(Flags::FORWARDED),
            x if Some(x) == keywords_id => keywords.retain(|k| view::is_protocol_keyword(k)),
            _ => {}
        }
    }
    for (id, v) in &pending {
        match *id {
            0x0E07 => {
                let f = int_of(Some(v)).unwrap_or(0) as i32;
                flags = if f & MSGFLAG_READ != 0 { flags.with(Flags::SEEN) } else { flags.without(Flags::SEEN) };
                flags = if f & MSGFLAG_UNSENT != 0 { flags.with(Flags::DRAFT) } else { flags.without(Flags::DRAFT) };
            }
            0x0E69 => {
                flags = if int_of(Some(v)).unwrap_or(0) != 0 { flags.with(Flags::SEEN) } else { flags.without(Flags::SEEN) };
            }
            view::id::FLAG_STATUS => {
                // `PidTagFlagStatus`: 2 flagged, 1 complete (`FLAG_COMPLETE`, not `\Flagged`), else not flagged.
                flags = flags.with_follow_up(int_of(Some(v)).unwrap_or(0) as i32);
            }
            view::id::ICON_INDEX => {
                flags = flags.without(Flags::ANSWERED).without(Flags::FORWARDED);
                match int_of(Some(v)) {
                    Some(261) => flags = flags.with(Flags::ANSWERED),
                    Some(262) => flags = flags.with(Flags::FORWARDED),
                    _ => {}
                }
            }
            view::id::LAST_VERB => match int_of(Some(v)) {
                Some(102 | 103) => flags = flags.with(Flags::ANSWERED),
                Some(104) => flags = flags.with(Flags::FORWARDED),
                _ => {}
            },
            x if Some(x) == keywords_id => {
                // The client is not shown the protocol keywords (`$MDNSent`), so its list says nothing about them.
                keywords.retain(|k| view::is_protocol_keyword(k));
                let sent: Vec<String> = match v {
                    PropValue::MvUnicode(l) => l.iter().take(1000).cloned().collect(),
                    PropValue::MvStr8(l) => l.iter().take(1000).map(|b| String::from_utf8_lossy(b).into_owned()).collect(),
                    _ => Vec::new(),
                };
                for k in sent {
                    if !keywords.contains(&k) {
                        keywords.push(k);
                    }
                }
            }
            _ => {}
        }
    }
    if associated {
        flags = flags.with(Flags::ASSOCIATED);
    }

    // Overlay: everything the model and the content do not own.
    let mut overlay_set: Vec<PropBlob> = Vec::new();
    let mut overlay_delete: Vec<u16> = deleted.clone();
    overlay_delete.extend([view::id::FLAG_STATUS, view::id::ICON_INDEX, view::id::LAST_VERB].into_iter().filter(|i| pending.contains_key(i)));

    let mut content_dirty = is_new || m.recips_dirty || m.atts_dirty;
    let mut subject: Option<String> = None;
    let mut raw: Option<Vec<u8>> = None;
    let mut props_json: Option<serde_json::Value> = None;
    let mut sent_at = None;
    let mut consumed: Vec<u16> = Vec::new();

    if is_mime {
        let prev_raw = match &existing {
            Some(it) if it.blob.is_some() => store.item_content(it).await.ok(),
            _ => None,
        };
        let mut doc: MimeDoc = match m.item.as_mut() {
            Some(v) => v.doc(env).await.map(|d| (*d).clone()).unwrap_or_default(),
            None => MimeDoc::default(),
        };
        // What a scrubbed message had, to leave its file alone when the client wrote it all as it was.
        let before = m.scrubbed.then(|| doc.clone());
        let bodies_kept = m.scrubbed && same_bodies(env, m).await;
        if m.scrubbed {
            (doc.from, doc.sender, doc.importance, doc.sensitivity) = (None, None, None, None);
            (doc.message_id, doc.in_reply_to, doc.references, doc.read_receipt_to) = (None, None, None, None);
            doc.reply_to.clear();
            doc.subject.clear();
        }
        for id in pending.keys().chain(deleted.iter()) {
            if is_mime_managed(*id) {
                content_dirty = true;
            }
        }
        // S/MIME goes by the class the client gives the message.
        let declared = env.named.id_of(&crate::named_defs::NAME_CONTENT_TYPE).and_then(|id| text_of(pending.get(&id)));
        if is_new || m.atts_dirty || declared.is_some() || pending.contains_key(&0x001A) {
            let smime = crate::smime::is_smime(&class).then(|| declared.or_else(|| doc.smime.clone()).unwrap_or_default());
            content_dirty |= smime != doc.smime;
            doc.smime = smime;
        }
        // Subject.
        if let Some(s) = text_of(pending.get(&0x0037)) {
            doc.subject = s;
        } else if pending.contains_key(&0x0E1D) || pending.contains_key(&0x003D) {
            let (cur_prefix, cur_norm) = pv::split_subject(&doc.subject);
            let prefix = text_of(pending.get(&0x003D)).unwrap_or(cur_prefix);
            let norm = text_of(pending.get(&0x0E1D)).unwrap_or(cur_norm);
            doc.subject = format!("{prefix}{norm}");
        }
        // A Rich Text body. Writing another body, or removing this one, replaces it.
        let filled = |id: u16| match pending.get(&id) {
            Some(PropValue::Binary(b)) => !b.is_empty(),
            Some(PropValue::Unicode(s)) => !s.is_empty(),
            _ => false,
        };
        let was_rtf = match m.item.as_mut() {
            Some(v) => v.rtf_native(env).await,
            None => false,
        };
        let mut rtf: Option<Vec<u8>> = None;
        if filled(0x1013) {
        } else if filled(crate::rtf::RTF) {
            if let Some(PropValue::Binary(b)) = pending.get(&crate::rtf::RTF) {
                rtf = Some(b.clone());
            }
        } else if was_rtf && m.atts_dirty && !filled(0x1000) && !deleted.contains(&crate::rtf::RTF) {
            // The places of the attachments in the HTML change with them.
            if let Some(PropValue::Binary(b)) = m.item.as_ref().and_then(|v| v.overlay.get(&crate::rtf::RTF)) {
                rtf = Some(b.clone());
            }
        }
        let rtf_gone = was_rtf && !filled(crate::rtf::RTF) && (filled(0x1013) || filled(0x1000) || deleted.contains(&crate::rtf::RTF) || pending.contains_key(&crate::rtf::RTF));
        if rtf_gone {
            (doc.html, doc.text) = (None, None);
            overlay_delete.push(crate::rtf::RTF);
        }
        content_dirty |= rtf.is_some() || rtf_gone;
        // Bodies.
        if let Some(PropValue::Unicode(s)) = pending.get(&0x1000) {
            doc.text = if s.is_empty() { None } else { Some(s.clone()) };
        } else if deleted.contains(&0x1000) {
            doc.text = None;
        }
        match pending.get(&0x1013) {
            Some(PropValue::Binary(b)) => doc.html = if b.is_empty() { None } else { Some(declare_html_charset(&pv::html_text(b, int_of(pending.get(&0x3FDE))))) },
            Some(PropValue::Unicode(s)) => doc.html = if s.is_empty() { None } else { Some(s.clone()) },
            _ if deleted.contains(&0x1013) => doc.html = None,
            _ => {}
        }
        // Addressing.
        let represented = resolve_sender(env, &pending, (0x0042, 0x0065, 0x0064, 0x5D02, 0x0041)).await;
        let sender = resolve_sender(env, &pending, (0x0C1A, 0x0C1F, 0x0C1E, 0x5D01, 0x0C19)).await;
        if let Some(p) = represented.clone() {
            doc.from = Some(p);
        }
        if let Some(p) = sender {
            if doc.from.is_none() {
                doc.from = Some(p.clone());
            } else if doc.from.as_ref().is_some_and(|f| !f.email.eq_ignore_ascii_case(&p.email)) {
                doc.sender = Some(p);
            }
        }
        // A message the client gave no sender has none (Exchange stores what the client set; the lab answers
        // ecNotFound for the sender and sent-representing properties of such a draft). The message file still needs a
        // From header: the mailbox's, marked as not the client's.
        let had_no_sender = existing.as_ref().is_some_and(|it| it.props.get(view::NO_SENDER_KEY).and_then(|v| v.as_bool()) == Some(true));
        let client_sender = represented.is_some() || pending.contains_key(&0x0C1F) || pending.contains_key(&0x0065);
        let no_sender = if client_sender { false } else { had_no_sender || doc.from.as_ref().is_none_or(|f| f.email.is_empty()) };
        if doc.from.as_ref().is_none_or(|f| f.email.is_empty()) {
            doc.from = Some(Person { name: env.identity.display_name.clone(), email: env.identity.address.clone() });
        }
        if let Some(n) = int_of(pending.get(&0x0017)) {
            doc.importance = Some(n.clamp(0, 2) as u8);
        }
        if let Some(n) = int_of(pending.get(&0x0036)) {
            doc.sensitivity = Some(n.clamp(0, 3) as u8);
        }
        if let Some(n) = int_of(pending.get(&0x0029)) {
            doc.read_receipt_to = if n != 0 { doc.from.as_ref().map(|f| f.email.clone()) } else { None };
        }
        if let Some(PropValue::Binary(b)) = pending.get(&0x004F) {
            doc.reply_to = reply_addresses(env, b).await;
        } else if deleted.contains(&0x004F) {
            doc.reply_to.clear();
        }
        if let Some(s) = text_of(pending.get(&0x1042)) {
            doc.in_reply_to = Some(s);
        }
        if let Some(s) = text_of(pending.get(&0x1039)) {
            doc.references = Some(s);
        }
        if let Some(s) = text_of(pending.get(&0x1035)) {
            doc.message_id = Some(s.trim_matches(['<', '>']).to_owned());
        }
        if let Some(PropValue::SysTime(t)) = pending.get(&0x0039)
            && let Some(dt) = pv::from_filetime(*t)
        {
            doc.date = Some(dt.timestamp());
            sent_at = Some(dt);
        }
        if is_new && doc.date.is_none() {
            doc.date = Some(chrono::Utc::now().timestamp());
        }
        if no_sender != had_no_sender {
            let mut props = existing.as_ref().map(|it| it.props.clone()).unwrap_or(serde_json::Value::Null);
            if !props.is_object() {
                props = serde_json::json!({});
            }
            if let Some(obj) = props.as_object_mut() {
                if no_sender {
                    obj.insert(view::NO_SENDER_KEY.to_owned(), serde_json::Value::Bool(true));
                } else {
                    obj.remove(view::NO_SENDER_KEY);
                }
            }
            props_json = Some(props);
        }
        if m.recips_dirty || is_new {
            // What the client wrote for each recipient beyond its name and address is kept with the item.
            let mut props = props_json.clone().or_else(|| existing.as_ref().map(|it| it.props.clone())).unwrap_or(serde_json::Value::Null);
            let kept = view::stored_recipients(&m.recips);
            let had = props.get(view::RECIPIENTS_KEY).is_some();
            if kept.is_some() || had {
                if !props.is_object() {
                    props = serde_json::json!({});
                }
                if let Some(obj) = props.as_object_mut() {
                    match kept {
                        Some(k) => {
                            obj.insert(view::RECIPIENTS_KEY.to_owned(), k);
                        }
                        None => {
                            obj.remove(view::RECIPIENTS_KEY);
                        }
                    }
                }
                props_json = Some(props);
            }
            doc.to.clear();
            doc.cc.clear();
            doc.bcc.clear();
            for rc in &m.recips {
                let p = rc.person();
                match rc.rtype & 0x0F {
                    RCPT_CC => doc.cc.push(p),
                    RCPT_BCC => doc.bcc.push(p),
                    _ => doc.to.push(p),
                }
            }
        }
        if m.atts_dirty || is_new {
            doc.attachments = m.atts.iter().map(|(_, a, _)| a.clone()).collect();
        }
        let mut made = None;
        if let Some(b) = &rtf {
            match crate::rtf::convert(b) {
                Some((html, text)) => {
                    doc.html = html.map(|h| declare_html_charset(&crate::rtf::place_attachments(&h, &mut m.atts)));
                    if doc.html.is_none() || !filled(0x1000) {
                        doc.text = Some(text);
                    }
                    doc.attachments = m.atts.iter().map(|(_, a, _)| a.clone()).collect();
                    made = doc.html.as_ref().or(doc.text.as_ref()).map(|b| crate::rtf::digest(b));
                }
                None => tracing::warn!(bytes = b.len(), "the Rich Text body cannot be read, the message goes out without it"),
            }
        }
        if rtf.is_some() || rtf_gone || pending.contains_key(&0x1013) {
            let mut props = props_json.clone().or_else(|| existing.as_ref().map(|it| it.props.clone())).unwrap_or(serde_json::Value::Null);
            if made.is_some() || props.get(crate::rtf::RTF_KEY).is_some() {
                if !props.is_object() {
                    props = serde_json::json!({});
                }
                if let Some(obj) = props.as_object_mut() {
                    match made {
                        Some(d) => obj.insert(crate::rtf::RTF_KEY.to_owned(), d.into()),
                        None => obj.remove(crate::rtf::RTF_KEY),
                    };
                }
                props_json = Some(props);
            }
        }
        if let Some(old) = before {
            if bodies_kept {
                (doc.text, doc.html) = (old.text.clone(), old.html.clone());
            }
            if same_content(&old, &doc) {
                content_dirty = false;
            }
        }
        if content_dirty {
            raw = Some(doc.build(prev_raw.as_deref()));
        }
        consumed.extend(pending.keys().copied().filter(|i| is_mime_managed(*i)));
    } else if let Some(_k) = kind {
        let prev_props = existing.as_ref().map_or(serde_json::Value::Null, |i| i.props.clone());
        let prev_subject = existing.as_ref().map(|i| i.subject.clone()).unwrap_or_default();
        // PidTagSubject is PidTagSubjectPrefix followed by PidTagNormalizedSubject (MS-OXCMSG 2.2.1.46); Outlook saves an
        // appointment with the two parts only (lab and exmail recordings), so they make the subject when it is not set.
        let mut pim_set = pending.clone();
        if !pending.contains_key(&0x0037) && (pending.contains_key(&0x0E1D) || pending.contains_key(&0x003D)) {
            let (cur_prefix, cur_norm) = pv::split_subject(&prev_subject);
            let prefix = text_of(pending.get(&0x003D)).unwrap_or(cur_prefix);
            let norm = text_of(pending.get(&0x0E1D)).unwrap_or(cur_norm);
            pim_set.insert(0x0037, PropValue::Unicode(format!("{prefix}{norm}")));
            consumed.extend([0x0E1D, 0x003D].into_iter().filter(|i| pending.contains_key(i)));
        }
        // Several properties name one field of the item; one the client wrote is not removed by another it did not.
        let mut pim_deleted = deleted.clone();
        if m.scrubbed {
            pim::keep_written_fields(&mut pim_deleted, &pim_set, &env.named);
        }
        let applied = pim::apply(&class, &prev_subject, &prev_props, &pim_set, &pim_deleted, &env.named);
        subject = Some(applied.subject);
        let mut applied_props = applied.props;
        if kind == Some(pim::Kind::Appointment) {
            pim::apply_exception_messages(&mut applied_props, &m.atts, &m.embedded, &env.named);
        }
        if m.atts_dirty {
            pim::set_file_attachments(&class, &mut applied_props, &m.atts);
        }
        if (m.recips_dirty || is_new) && kind == Some(pim::Kind::Appointment) {
            set_attendees(&mut applied_props, &m.recips);
        }
        props_json = Some(applied_props);
        consumed.extend(applied.consumed);
    } else {
        // Generic message (folder-associated configuration items and unknown classes): the overlay holds it all.
        if let Some(s) = text_of(pending.get(&0x0037)) {
            subject = Some(s);
            consumed.push(0x0037);
        }
        // An associated message has a recipient table and attachments like any message
        // (`MapiMessage`); they are kept in the item's props (`ex_store::assoc`).
        if m.recips_dirty || m.atts_dirty {
            let mut props = existing.as_ref().map_or(serde_json::Value::Null, |i| i.props.clone());
            if !props.is_object() {
                props = serde_json::json!({});
            }
            let mut doc = MimeDoc::default();
            for rc in &m.recips {
                let p = rc.person();
                match rc.rtype & 0x0F {
                    RCPT_CC => doc.cc.push(p),
                    RCPT_BCC => doc.bcc.push(p),
                    _ => doc.to.push(p),
                }
            }
            doc.attachments = m.atts.iter().map(|(_, a, _)| a.clone()).collect();
            let stored = if m.recips.is_empty() && doc.attachments.is_empty() { None } else { ex_store::assoc::associated_content_value(&doc.build(None)) };
            if let Some(obj) = props.as_object_mut() {
                match stored {
                    Some(v) => {
                        obj.insert(ex_store::ASSOCIATED_CONTENT_KEY.to_owned(), v);
                    }
                    None => {
                        obj.remove(ex_store::ASSOCIATED_CONTENT_KEY);
                    }
                }
                match view::stored_recipients(&m.recips) {
                    Some(k) => {
                        obj.insert(view::RECIPIENTS_KEY.to_owned(), k);
                    }
                    None => {
                        obj.remove(view::RECIPIENTS_KEY);
                    }
                }
            }
            props_json = Some(props);
        }
    }

    for (id, v) in &pending {
        if consumed.contains(id) || is_flag_prop(*id) || is_computed(*id) || *id == 0x001A || Some(*id) == keywords_id {
            continue;
        }
        // A subject-ish value of a PIM or generic item is also served from the item row.
        overlay_set.push(pv::to_blob(*id, v));
    }
    overlay_delete.retain(|i| !overlay_set.iter().any(|b| (b.tag >> 16) as u16 == *i));

    let item = match existing {
        Some(it) => {
            let up = MessageUpdate {
                item_class: (class != it.item_class).then(|| class.clone()),
                subject,
                raw,
                props: props_json,
                flags: (flags != it.flags).then_some(flags),
                keywords: (keywords != it.keywords).then(|| keywords.clone()),
                received_at: None,
                sent_at,
                overlay_set,
                overlay_delete,
            };
            store.update_message(account, it.id, up).await
        }
        None => {
            let new = NewMessage {
                item_class: class.clone(),
                subject: subject.unwrap_or_default(),
                associated,
                flags,
                keywords: keywords.clone(),
                raw,
                props: props_json.unwrap_or(serde_json::Value::Null),
                received_at: None,
                sent_at,
                overlay: overlay_set,
            };
            store.create_message(account, m.folder, new).await
        }
    }
    .map_err(|e| match e {
        ex_store::Error::QuotaExceeded(ex_store::QuotaKind::PublicFolder) => EC_QUOTA_EXCEEDED,
        ex_store::Error::QuotaExceeded(ex_store::QuotaKind::PublicFolderItemSize) => EC_MAX_SUBMISSION_EXCEEDED,
        e => {
            tracing::warn!(error = %e, "saving message failed");
            EC_ERROR
        }
    })?;

    let id = item.id;
    if associated && class.eq_ignore_ascii_case(crate::junk_rule::CLASS) {
        crate::junk_rule::saved(env, &item).await;
    }
    // The creator is recorded once, when the message is first saved (`TopMessage.SetCreatorSecurityIdentifier`);
    // the "owned" rights apply to the messages a user created. Times a client set are kept.
    if is_new {
        let _ = store.set_item_creator(account, id, env.access.user).await;
    }
    let time_of = |id: u16| match pending.get(&id) {
        Some(PropValue::SysTime(ft)) => pv::from_filetime(*ft).map(|d| d.timestamp_millis()),
        _ => None,
    };
    let (created, modified) = (time_of(0x3007), time_of(0x3008));
    if created.is_some() || modified.is_some() {
        let _ = store.set_item_times(account, id, created, modified).await;
    }
    let overlay = store.item_overlay(account, id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
    m.class = item.item_class.clone();
    m.folder = item.folder_id;
    m.item = Some(ItemView::new(item, overlay));
    m.pending.clear();
    m.deleted.clear();
    m.recips_dirty = false;
    m.atts_dirty = false;
    m.scrubbed = false;
    Ok(id)
}

/// The HTML body as the store keeps it: a document that declares no character set gets a `Content-Type` meta tag
/// (The HTML conversion on write; lab: `<html><body>` becomes `<html>\r\n<head>\r\n<meta ...></head>\r\n<body>`, an
/// existing head gets the tag first, a fragment gets it in front). The lab names `us-ascii` for ASCII and
/// `iso-8859-1` otherwise; the body is kept in UTF-8 here, so non-ASCII text is declared `utf-8`.
pub(crate) fn declare_html_charset(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    if lower.contains("http-equiv=\"content-type\"") || lower.contains("http-equiv=content-type") || lower.contains("<meta charset") {
        return html.to_owned();
    }
    let cs = if html.is_ascii() { "us-ascii" } else { "utf-8" };
    let meta = format!("<meta http-equiv=\"Content-Type\" content=\"text/html; charset={cs}\">");
    if let Some(at) = lower.find("<head>") {
        let end = at + "<head>".len();
        return format!("{}\r\n{meta}{}", &html[..end], &html[end..]);
    }
    if let Some(at) = lower.find("<html>") {
        let end = at + "<html>".len();
        return format!("{}\r\n<head>\r\n{meta}</head>\r\n{}", &html[..end], &html[end..]);
    }
    format!("{meta}{html}")
}

#[cfg(test)]
mod html_tests {
    use super::declare_html_charset;

    #[test]
    fn charset_meta_is_inserted_like_the_lab_does() {
        assert_eq!(
            declare_html_charset("<html><body>hi there</body></html>"),
            "<html>\r\n<head>\r\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=us-ascii\"></head>\r\n<body>hi there</body></html>"
        );
        assert_eq!(declare_html_charset("<p>x</p>"), "<meta http-equiv=\"Content-Type\" content=\"text/html; charset=us-ascii\"><p>x</p>");
        assert_eq!(
            declare_html_charset("<html><head><title>t</title></head><body>a</body></html>"),
            "<html><head>\r\n<meta http-equiv=\"Content-Type\" content=\"text/html; charset=us-ascii\"><title>t</title></head><body>a</body></html>"
        );
        let done = "<html><head><meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\"></head></html>";
        assert_eq!(declare_html_charset(done), done);
    }
}

#[cfg(test)]
mod recipient_row_tests {
    use super::parse_recipient_row;
    use crate::wire::{Reader, Writer};

    fn ex_row(prefix_used: u8, dn: &str) -> Vec<u8> {
        let mut w = Writer::new();
        // Flags: EX, display name, unicode.
        w.u16(0x0001 | 0x0010 | 0x0200).u8(prefix_used).u8(0).cstr(dn).utf16z("Bob Builder");
        w.u16(0).u8(0); // no columns, then the row flag byte
        w.into_vec()
    }

    #[test]
    fn a_legacy_dn_that_uses_the_connect_prefix_is_stale() {
        // Exchange's DnPrefix is empty: a whole DN is an EX recipient, one that uses a prefix is kept by name only
        // (RecipientTranslator: "the client is using stale DNPrefix data").
        let dn = "/o=First Organization/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=bob";
        let row = parse_recipient_row(&mut Reader::new(&ex_row(0, dn)), &[], 1252).unwrap();
        assert_eq!((row.addr_type.as_deref(), row.x500.as_deref()), (Some("EX"), Some(dn)));
        let row = parse_recipient_row(&mut Reader::new(&ex_row(1, &dn[1..])), &[], 1252).unwrap();
        assert_eq!((row.addr_type, row.x500, row.name.as_str()), (None, None, "Bob Builder"));
    }
}
