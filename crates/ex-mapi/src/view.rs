//! Property views: what a client sees of a folder, a message, an attachment or a recipient.
//!
//! A view combines three sources, in this order of precedence: properties computed from the store
//! (ids, flags, times, counts, change keys), properties derived from the message content (MIME or the
//! PIM model), and the stored overlay of properties the client set that have no other home.

use crate::env::Env;
use crate::ids::{StoreId, fid_for_folder_row, mid_for_item_row};
use crate::mimeview::{Att, MimeDoc, Person};
use crate::named::NamedMap;
use crate::pim;
use crate::props::{PropTag, PropValue, pt};
use crate::pv::{self, PropMap};
use ex_store::{Folder, FolderCounts, FolderRole, Item};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

// ---- tags used here (MS-OXPROPS) -------------------------------------------------------------------------

pub mod id {
    pub const RECIPIENT_TYPE: u16 = 0x0C15;
    pub const ROWID: u16 = 0x3000;
    pub const NATIVE_BODY: u16 = 0x1016;
    pub const ASSOC_CONTENT_COUNT: u16 = 0x3617;
    pub const ICON_INDEX: u16 = 0x1080;
    pub const FLAG_STATUS: u16 = 0x1090;
    pub const LAST_VERB: u16 = 0x1081;
    pub const KEYWORDS_PLACEHOLDER: u16 = 0xFFFF;
}

use crate::ptags as t;

pub const OBJECT_FOLDER: i32 = 3;
pub const OBJECT_MESSAGE: i32 = 5;
pub const OBJECT_ATTACH: i32 = 7;
pub const OBJECT_MAILUSER: i32 = 6;

pub const MSGFLAG_READ: i32 = 0x01;
pub const MSGFLAG_UNMODIFIED: i32 = 0x02;
pub const MSGFLAG_SUBMIT: i32 = 0x04;
pub const MSGFLAG_UNSENT: i32 = 0x08;
pub const MSGFLAG_HASATTACH: i32 = 0x10;
pub const MSGFLAG_FROMME: i32 = 0x20;
pub const MSGFLAG_ASSOCIATED: i32 = 0x40;

/// Whether a keyword of an item is a flag another protocol keeps there (`$MDNSent`, `\Seen`), not a category.
pub(crate) fn is_protocol_keyword(k: &str) -> bool {
    k.starts_with('$') || k.starts_with('\\')
}

/// A multi-value property id for the keyword (category) list: PidNameKeywords in PS_PUBLIC_STRINGS.
pub fn keywords_def() -> &'static crate::named::NamedDef {
    &crate::named_defs::NAME_KEYWORDS
}

// ---- has-attachment cache --------------------------------------------------------------------------------

/// Remembers per content hash whether the message has real attachments so tables and restrictions do not
/// have to read every message file.
static ATTACH_CACHE: LazyLock<Mutex<HashMap<String, bool>>> = LazyLock::new(Mutex::default);
const ATTACH_CACHE_MAX: usize = 200_000;

fn attach_cached(key: &str) -> Option<bool> {
    ATTACH_CACHE.lock().ok()?.get(key).copied()
}

fn attach_remember(key: &str, v: bool) {
    if let Ok(mut m) = ATTACH_CACHE.lock() {
        if m.len() >= ATTACH_CACHE_MAX {
            m.clear();
        }
        m.insert(key.to_owned(), v);
    }
}

// ---- recipients ------------------------------------------------------------------------------------------

pub const RCPT_TO: u8 = 1;
pub const RCPT_CC: u8 = 2;
pub const RCPT_BCC: u8 = 3;

#[derive(Debug, Clone, PartialEq)]
pub struct Recip {
    pub row_id: u32,
    pub rtype: u8,
    pub name: String,
    pub email: String,
    /// Extra recipient properties the client sent (by id), kept for read-back.
    pub extra: PropMap,
}

impl Recip {
    pub fn person(&self) -> Person {
        Person { name: self.name.clone(), email: self.email.clone() }
    }

    pub fn display(&self) -> &str {
        if self.name.is_empty() { &self.email } else { &self.name }
    }
}

/// Key of a mail item's `props` that keeps what the client wrote for each recipient beyond its name and address (an
/// address book recipient's address type, legacy DN, entry ID, ...). Exchange stores a recipient's properties as the
/// client wrote them; the message file keeps only the name and the SMTP address.
pub const RECIPIENTS_KEY: &str = "recipients";

/// The key of a mail item's `props` marking a message the client saved without a sender: until a client sets one, it
/// has no sender or sent-representing properties (its message file carries the mailbox as From).
pub const NO_SENDER_KEY: &str = "no_sender";

/// The `props` value that keeps the recipients' own properties, None when no recipient has any.
pub fn stored_recipients(recips: &[Recip]) -> Option<serde_json::Value> {
    if recips.iter().all(|r| r.extra.is_empty()) {
        return None;
    }
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    Some(serde_json::Value::Array(
        recips
            .iter()
            .map(|r| {
                let props: Vec<String> = r.extra.iter().map(|(id, v)| pv::to_blob(*id, v)).map(|b| format!("{:08x}:{}", b.tag, hex(&b.value))).collect();
                serde_json::json!({ "type": r.rtype & 0x0F, "email": r.email, "name": r.name, "props": props })
            })
            .collect(),
    ))
}

/// The recipients of a message file with the properties kept for them in the item's `props` ([`RECIPIENTS_KEY`]):
/// each kept recipient goes to the first unmatched one of the same type and address (or name, without an address).
pub fn recipients_of_item(doc: &MimeDoc, props: &serde_json::Value) -> Vec<Recip> {
    let mut recips = recipients_of(doc);
    let Some(kept) = props.get(RECIPIENTS_KEY).and_then(|v| v.as_array()) else {
        return recips;
    };
    let unhex = |s: &str| (0..s.len() / 2).map(|i| u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()).collect::<Option<Vec<u8>>>();
    let mut used = vec![false; kept.len()];
    for r in &mut recips {
        let found = kept.iter().enumerate().find(|(i, k)| {
            !used[*i]
                && k.get("type").and_then(|v| v.as_u64()) == Some(u64::from(r.rtype & 0x0F))
                && match k.get("email").and_then(|v| v.as_str()) {
                    Some(e) if !e.is_empty() || !r.email.is_empty() => e.eq_ignore_ascii_case(&r.email),
                    _ => k.get("name").and_then(|v| v.as_str()) == Some(r.name.as_str()),
                }
        });
        let Some((i, k)) = found else { continue };
        used[i] = true;
        let blobs: Vec<ex_store::PropBlob> = k
            .get("props")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let (tag, value) = v.as_str()?.split_once(':')?;
                Some(ex_store::PropBlob { tag: u32::from_str_radix(tag, 16).ok()?, value: unhex(value)? })
            })
            .collect();
        r.extra = pv::from_blobs(&blobs);
    }
    recips
}

pub fn recipients_of(doc: &MimeDoc) -> Vec<Recip> {
    let mut out = Vec::new();
    for (list, ty) in [(&doc.to, RCPT_TO), (&doc.cc, RCPT_CC), (&doc.bcc, RCPT_BCC)] {
        for p in list {
            out.push(Recip { row_id: out.len() as u32, rtype: ty, name: p.name.clone(), email: p.email.clone(), extra: PropMap::new() });
        }
    }
    out
}

/// Value of a recipient column (recipient rows of OpenMessage/ReadRecipients, attachment-less tables).
pub fn recip_prop(r: &Recip, tag: PropTag, cpid: u32) -> Option<PropValue> {
    // What the client wrote for the recipient reads back as written (Exchange keeps the recipient's properties);
    // the rest is derived from its name and SMTP address.
    if let Some(v) = r.extra.get(&tag.id()).filter(|_| tag.id() != 0x3001) {
        return pv::coerce(v, tag, cpid);
    }
    let v = match tag.id() {
        0x3001 | 0x5FF6 | 0x3A20 => PropValue::Unicode(r.display().to_owned()),
        0x3002 => PropValue::Unicode("SMTP".into()),
        0x3003 | 0x39FE => PropValue::Unicode(r.email.clone()),
        0x0C15 => PropValue::I32(i32::from(r.rtype)),
        0x3000 => PropValue::I32(r.row_id as i32),
        0x0FFE => PropValue::I32(OBJECT_MAILUSER),
        0x3900 => PropValue::I32(0),
        0x3905 => PropValue::I32(0),
        // An address book recipient's entry ID is the one the client gave it (PidTagRecipientEntryId), its search key
        // ADDRTYPE:ADDRESS of its own address type (an EX recipient's legacy DN).
        0x0FFF | 0x5FF7 => match (r.extra.get(&0x5FF7).or_else(|| r.extra.get(&0x0FFF)), recip_ex_dn(r)) {
            (Some(v @ PropValue::Binary(_)), _) => v.clone(),
            _ => PropValue::Binary(pv::one_off_entry_id(r.display(), "SMTP", &r.email)),
        },
        0x300B | 0x0FF9 => match recip_ex_dn(r) {
            Some(dn) => {
                let mut v = b"EX:".to_vec();
                v.extend(dn.to_ascii_uppercase().bytes());
                v.push(0);
                PropValue::Binary(v)
            }
            None => PropValue::Binary(pv::smtp_search_key(&r.email)),
        },
        0x5FFD => PropValue::I32(1),
        0x5FFF => PropValue::I32(0),
        0x0FF6 => PropValue::Binary((r.row_id).to_le_bytes().to_vec()),
        id => r.extra.get(&id)?.clone(),
    };
    pv::coerce(&v, tag, cpid)
}

/// The legacy DN of an Exchange (EX) recipient, as the client wrote it.
fn recip_ex_dn(r: &Recip) -> Option<&str> {
    match (r.extra.get(&0x3002), r.extra.get(&0x3003)) {
        (Some(PropValue::Unicode(t)), Some(PropValue::Unicode(dn))) if t.eq_ignore_ascii_case("EX") => Some(dn),
        _ => None,
    }
}

// ---- common helpers ---------------------------------------------------------------------------------------

fn s(v: impl Into<String>) -> PropValue {
    PropValue::Unicode(v.into())
}

fn b(v: bool) -> PropValue {
    PropValue::Bool(v)
}

fn i(v: i32) -> PropValue {
    PropValue::I32(v)
}

/// Which Recoverable Items folder `folder_id` is, if it is one.
pub(crate) fn dumpster_folder_of(env: &Env, folder_id: i64) -> Option<ex_store::DumpsterFolder> {
    let special = env.folders.get(folder_id)?.special.as_deref()?;
    ex_store::DumpsterFolder::ALL.into_iter().find(|d| d.special() == special)
}

fn time(dt: chrono::DateTime<chrono::Utc>) -> PropValue {
    PropValue::SysTime(pv::filetime(dt))
}

/// A time the store recorded in milliseconds, or the delivery time for rows that predate the column.
fn stored_time(ms: i64, fallback: chrono::DateTime<chrono::Utc>) -> PropValue {
    time(if ms > 0 { chrono::DateTime::from_timestamp_millis(ms).unwrap_or(fallback) } else { fallback })
}

/// PidTagCreatorName / PidTagCreatorEntryId of the account that created a message.
async fn creator_prop(env: &Env, account: i64, id: u16) -> Option<PropValue> {
    if account == env.access.user {
        return Some(if id == 0x3FF8 { s(env.access.user_name.clone()) } else { PropValue::Binary(env.access.user_entry_id.clone()) });
    }
    let a = env.store().account(account).await.ok()?;
    let ident = crate::ids::MailboxIdentity::new(a.id, &a.primary_address, &a.display_name, &env.state.config.hostname);
    Some(if id == 0x3FF8 { s(a.display_name.clone()) } else { PropValue::Binary(ident.address_book_entry_id()) })
}

fn person_props(tag_id: u16, p: &Person, env: &Env) -> Option<PropValue> {
    // Both the "sender" (0x0C1x) and "sent representing" (0x004x, 0x0065) families.
    let empty = p.is_empty();
    if empty {
        return None;
    }
    Some(match tag_id {
        0x0C1A | 0x0042 | 0x5D0B => s(p.display()),
        0x0C1E | 0x0064 => s("SMTP"),
        0x0C1F | 0x0065 | 0x5D01 | 0x5D02 => s(p.email.clone()),
        0x0C19 | 0x0041 => PropValue::Binary(pv::one_off_entry_id(p.display(), "SMTP", &p.email)),
        0x0C1D | 0x003B => PropValue::Binary(pv::smtp_search_key(&p.email)),
        _ => {
            let _ = env;
            return None;
        }
    })
}

// ---- messages --------------------------------------------------------------------------------------------

/// A stored message (or FAI, or PIM item) with lazily loaded content.
pub struct ItemView {
    pub item: Item,
    pub overlay: PropMap,
    doc: Option<Arc<MimeDoc>>,
    doc_loaded: bool,
    pim: Option<Arc<PropMap>>,
    /// The names the PIM projection needs are registered in the mailbox.
    names_ready: bool,
    /// The entry ids of the contacts a distribution list contains (loaded with the names).
    links: Arc<pim::Links>,
    /// ICS bookkeeping (change numbers and imported identity), loaded on first use.
    ics: Option<ex_store::IcsMeta>,
    /// The stored `PidTagMessageSize`, set in bulk by the table code or loaded on first use.
    msg_size: Option<i64>,
    /// The message of an attachment: it is in no folder.
    pub embedded: bool,
}

impl ItemView {
    pub fn new(item: Item, overlay: PropMap) -> Self {
        Self { item, overlay, doc: None, doc_loaded: false, pim: None, names_ready: false, links: Arc::default(), ics: None, msg_size: None, embedded: false }
    }

    pub fn set_msg_size(&mut self, size: i64) {
        self.msg_size = Some(size);
    }

    pub fn fid(&self) -> StoreId {
        fid_for_folder_row(self.item.folder_id)
    }

    pub fn mid(&self) -> StoreId {
        mid_for_item_row(self.item.id)
    }

    pub fn is_mime(&self) -> bool {
        self.item.blob.is_some()
    }

    /// The parsed message content, loaded on first use. `None` for non-MIME items or unreadable files.
    pub async fn doc(&mut self, env: &Env) -> Option<Arc<MimeDoc>> {
        if !self.doc_loaded {
            self.doc_loaded = true;
            if self.item.blob.is_some() {
                match env.store().item_content(&self.item).await {
                    Ok(raw) => self.doc = Some(Arc::new(MimeDoc::parse_as(&raw, &self.item.item_class))),
                    Err(e) => tracing::warn!(item = self.item.id, error = %e, "message content unreadable"),
                }
            }
        }
        self.doc.clone()
    }

    /// Whether the message stores its body in RTF: what Outlook wrote is still what the message file was made from, or the
    /// file has no body at all (messages saved before the RTF was converted).
    pub async fn rtf_native(&mut self, env: &Env) -> bool {
        if self.item.blob.is_none() || !matches!(self.overlay.get(&crate::rtf::RTF), Some(PropValue::Binary(b)) if !b.is_empty()) {
            return false;
        }
        let made = self.item.props.get(crate::rtf::RTF_KEY).and_then(|v| v.as_str()).map(str::to_owned);
        let Some(doc) = self.doc(env).await else { return false };
        match (doc.html.as_ref().or(doc.text.as_ref()).filter(|b| !b.trim().is_empty()), made) {
            (Some(body), Some(made)) => crate::rtf::digest(body) == made,
            (Some(_), None) => false,
            (None, _) => true,
        }
    }

    /// The attachments of the message as an open message holds them.
    pub async fn attachments(&mut self, env: &Env, doc: &MimeDoc) -> Vec<(u32, Att, PropMap)> {
        let mut atts: Vec<_> = doc.attachments.iter().enumerate().map(|(i, a)| (i as u32, a.clone(), PropMap::new())).collect();
        if !atts.is_empty() && self.rtf_native(env).await {
            crate::rtf::set_positions(doc.html.as_deref().unwrap_or_default(), &mut atts);
        }
        atts
    }

    /// The document that holds the recipients and attachments of the message: its message file, or for an associated
    /// message (no file) the recipient and attachment document kept in its props (`ex_store::assoc`).
    pub async fn content_doc(&mut self, env: &Env) -> Option<Arc<MimeDoc>> {
        if self.item.blob.is_some() {
            return self.doc(env).await;
        }
        ex_store::assoc::associated_content_raw(&self.item).map(|raw| Arc::new(MimeDoc::parse(&raw)))
    }

    /// Replaces the cached content (after an edit).
    pub fn set_doc(&mut self, doc: Arc<MimeDoc>) {
        self.doc = Some(doc);
        self.doc_loaded = true;
    }

    /// Properties of a non-MIME item as derived from the PIM model.
    /// Registers the names the projection of the item needs, once per view.
    async fn ensure_names(&mut self, env: &Env) {
        if !self.names_ready {
            self.names_ready = true;
            pim::ensure_names(env, &self.item.item_class, &self.item.subject, &self.item.props).await;
            if pim::is_dist_list(&self.item.item_class) {
                let mut links = pim::Links::new();
                for row in pim::member_contacts(&self.item.props) {
                    if let Ok(contact) = env.store().item(env.account(), row).await {
                        links.insert(row, env.message_entry_id(contact.folder_id, row));
                    }
                }
                self.links = Arc::new(links);
            }
        }
    }

    fn pim_map(&mut self, named: &NamedMap) -> Arc<PropMap> {
        if self.pim.is_none() {
            self.pim = Some(Arc::new(pim::to_props_with(&self.item.item_class, &self.item.subject, &self.item.props, named, &self.links)));
        }
        self.pim.clone().unwrap_or_default()
    }

    pub async fn has_attachments(&mut self, env: &Env) -> bool {
        let Some(key) = self.item.blob.clone() else {
            if let Some(d) = self.content_doc(env).await {
                return d.has_attachments();
            }
            // A series with modified occurrences has one exception attachment each.
            return (pim::kind_of(&self.item.item_class) == Some(pim::Kind::Appointment) && !pim::exception_attachments(&self.item.props).is_empty())
                || pim::has_file_attachments(&self.item.item_class, &self.item.props)
                || !pim::contact_photo_attachments(&self.item.item_class, &self.item.props).is_empty();
        };
        if let Some(v) = attach_cached(&key) {
            return v;
        }
        let v = self.doc(env).await.is_some_and(|d| d.has_attachments());
        attach_remember(&key, v);
        v
    }

    pub async fn message_flags(&mut self, env: &Env) -> i32 {
        // A message a client created and saved is unsent and was read by its creator (lab 0x408, 0x409 once read),
        // it is not "unmodified" and not "from me" until it is submitted. A delivered message is unmodified and gets
        // EverRead with the first read (MS-OXCMSG).
        const MSGFLAG_EVERREAD: i32 = 0x0000_0400;
        let f = self.item.flags;
        let draft = f.contains(ex_store::Flags::DRAFT);
        let mut v = if draft { MSGFLAG_UNSENT | MSGFLAG_EVERREAD } else { MSGFLAG_UNMODIFIED };
        if f.contains(ex_store::Flags::SEEN) {
            v |= MSGFLAG_READ | MSGFLAG_EVERREAD;
        }
        if f.contains(ex_store::Flags::ASSOCIATED) {
            v |= MSGFLAG_ASSOCIATED;
        }
        // A pending receipt shows as mfNotifyRead / mfNotifyUnread (lab: 0x322 until it is sent or dropped).
        if !env.public && f.contains(ex_store::Flags::READ_RECEIPT_PENDING) {
            v |= 0x100;
        }
        if !env.public && f.contains(ex_store::Flags::NOT_READ_RECEIPT_PENDING) {
            v |= 0x200;
        }
        if self.has_attachments(env).await {
            v |= MSGFLAG_HASATTACH;
        }
        let from = pv::first_address(&self.item.from_addr).1;
        if !draft && !from.is_empty() && from.eq_ignore_ascii_case(&env.identity.address) {
            v |= MSGFLAG_FROMME;
        }
        v
    }

    /// Supplies the ICS bookkeeping when the caller already has it (a sync download).
    pub fn set_ics(&mut self, meta: ex_store::IcsMeta) {
        self.ics = Some(meta);
    }

    async fn ensure_ics(&mut self, env: &Env) -> &ex_store::IcsMeta {
        if self.ics.is_none() {
            let m = match env.store().item_ics(env.account(), self.item.id).await {
                Ok(i) => i.meta,
                Err(_) => ex_store::IcsMeta { change_cn: self.item.modseq, ..Default::default() },
            };
            self.ics = Some(m);
        }
        self.ics.as_ref().expect("just set")
    }

    /// The change number of the last content change (what PidTagChangeNumber reports).
    pub async fn change_number(&mut self, env: &Env) -> i64 {
        let modseq = self.item.modseq;
        let m = self.ensure_ics(env).await;
        if m.change_cn > 0 { m.change_cn } else { modseq }
    }

    pub async fn change_key(&mut self, env: &Env) -> Vec<u8> {
        let cn = self.change_number(env).await;
        let m = self.ensure_ics(env).await;
        crate::ics::change_key_of(&env.identity.repl_guid, m, cn)
    }

    /// The value of a property, converted to the requested type. `None` is "not found".
    pub async fn get(&mut self, env: &Env, tag: PropTag) -> Option<PropValue> {
        if tag.id() == id::NATIVE_BODY && self.rtf_native(env).await {
            return pv::coerce(&i(2), tag, env.cpid);
        }
        let v = self.get_raw(env, tag).await?;
        pv::coerce(&v, tag, env.cpid)
    }

    async fn get_raw(&mut self, env: &Env, tag: PropTag) -> Option<PropValue> {
        let idn = tag.id();
        if matches!(idn, 0x65E0 | 0x65E2 | 0x65E3 | 0x67A4 | 0x674A | 0x3007 | 0x3008 | 0x670A | 0x6709 | 0x3FF8 | 0x3FF9 | 0x3FFA | 0x3FFB) {
            self.ensure_ics(env).await;
        }
        let it = &self.item;
        let ident = &env.identity;
        let ics = self.ics.clone().unwrap_or_default();
        let cn = if ics.change_cn > 0 { ics.change_cn } else { it.modseq };
        // 1. Computed from the store.
        let computed = match idn {
            0x0FFF => Some(PropValue::Binary(env.message_entry_id(it.folder_id, it.id))),
            // A message a client created with an id of its reserved range keeps that id (ids::client_alias).
            0x674A => Some(PropValue::I64(crate::ids::client_alias(&ident.repl_guid, ics.src_key.as_deref()).unwrap_or_else(|| mid_for_item_row(it.id)).raw() as i64)),
            0x6748 => Some(PropValue::I64(fid_for_folder_row(it.folder_id).raw() as i64)),
            0x0E17 => Some(i(0)), // PidTagMsgStatus
            // The stored index, which a client may have
            // set (`SetMessageConversationIndex` writes the same column). exmail keeps the delivery stamp in the item row
            // and a client's value in the overlay.
            0x0071 => match self.overlay.get(&0x0071) {
                Some(v) => Some(v.clone()),
                None => it.conv_index.clone().map(PropValue::Binary),
            },
            0x3013 => self.conversation_id().map(PropValue::Binary),
            0x6749 => Some(PropValue::I64(fid_for_folder_row(it.folder_id).raw() as i64)),
            0x0E09 if tag.ptype() == pt::SVREID => Some(PropValue::ServerId(
                crate::props::ServerId { fid: fid_for_folder_row(it.folder_id), mid: crate::ids::StoreId::new(0, 0), instance: 0 }.encode(),
            )),
            0x0E09 => Some(PropValue::Binary(env.folder_entry_id(it.folder_id))),
            // The name
            // of the message's own folder, also in a search folder. Outlook groups "All Outlook items" results by it.
            0x0E05 if self.embedded => None,
            0x0E05 => env.folders.get(it.folder_id).map(|f| s(f.display_name.clone())),
            0x0FF9 => Some(PropValue::Binary(ident.mailbox_guid.as_bytes().to_vec())),
            0x0FF6 => Some(PropValue::Binary((it.id as u32).to_le_bytes().to_vec())),
            0x0FFE => Some(i(OBJECT_MESSAGE)),
            0x001A => Some(s(it.item_class.clone())),
            0x0E08 => {
                let size = match self.msg_size {
                    Some(s) => s,
                    None => {
                        let s = env.store().message_size(env.account(), self.item.id).await.unwrap_or(self.item.size);
                        self.msg_size = Some(s);
                        s
                    }
                };
                Some(if tag.ptype() == pt::I8 { PropValue::I64(size) } else { i(size.clamp(0, i32::MAX as i64) as i32) })
            }
            0x0E06 => Some(time(it.received_at)),
            // `PidTagDeliveryOrRenewTime` (`ItemSchema.ReceivedOrRenewTime`): the renew time (a pinned message has
            // `Util.PinnedItemValue`) when there is one, else the delivery time.
            0x0F02 => Some(match self.overlay.get(&0x0F01) {
                Some(v @ PropValue::SysTime(_)) => v.clone(),
                _ => time(it.received_at),
            }),
            0x668F => match dumpster_folder_of(env, it.folder_id) {
                Some(which) => env.store().dumpster_items(env.account(), which).await.ok().and_then(|v| v.into_iter().find(|d| d.item.id == it.id)).map(|d| time(d.deleted_at)),
                None => None,
            },
            0x3007 => Some(stored_time(ics.created_ms, it.received_at)),
            0x3008 | 0x670A | 0x6709 => Some(stored_time(ics.modified_ms, it.received_at)),
            // Computed from the creator the store recorded (`TopMessage.GetCreatorSecurityIdentifier`).
            0x3FF8 | 0x3FF9 => match ics.creator {
                Some(c) => creator_prop(env, c, idn).await,
                None => None,
            },
            // The last modifier is recorded like the creator (lab: the mailbox owner for a client-saved message).
            0x3FFA | 0x3FFB => match ics.creator {
                Some(c) => creator_prop(env, c, if idn == 0x3FFA { 0x3FF8 } else { 0x3FF9 }).await,
                None => None,
            },
            // A message's search key is a 16 byte unique value: the one given at creation (stored), else derived.
            0x300B if !self.overlay.contains_key(&0x300B) => {
                let mut k = ident.mailbox_guid.as_bytes().to_vec();
                k[8..].copy_from_slice(&mid_for_item_row(it.id).raw().to_le_bytes());
                Some(PropValue::Binary(k))
            }
            0x0039 => it.sent_at.map(time),
            0x65E2 => Some(PropValue::Binary(crate::ics::change_key_of(&ident.repl_guid, &ics, cn))),
            0x65E3 => Some(PropValue::Binary(crate::ics::pcl_of(&ident.repl_guid, &ics, cn))),
            0x65E0 => Some(PropValue::Binary(ics.src_key.clone().unwrap_or_else(|| pv::xid(&ident.repl_guid, mid_for_item_row(it.id).globcnt)))),
            0x65E1 => Some(PropValue::Binary(pv::xid(&ident.repl_guid, fid_for_folder_row(it.folder_id).globcnt))),
            // Outlook resolves the low 16 bits as a replica id (RopLongTermIdFromId).
            0x67A4 => Some(PropValue::I64(cn_value(cn))),
            0x0FF4 | 0x0FF7 => {
                let creator = env.is_creator(it.id).await;
                let folder = it.folder_id;
                let can = |r| env.message_allows(folder, creator, r, true);
                if idn == 0x0FF7 {
                    Some(i(i32::from(can(crate::rights::sd::WRITE_PROPERTY))))
                } else {
                    let mut a = 0;
                    if can(crate::rights::sd::READ_PROPERTY) {
                        a |= 0x2;
                    }
                    if can(crate::rights::sd::WRITE_PROPERTY) {
                        a |= 0x1;
                    }
                    if can(crate::rights::sd::DELETE) {
                        a |= 0x4;
                    }
                    Some(i(a))
                }
            }
            0x0E69 => Some(b(it.flags.contains(ex_store::Flags::SEEN))),
            0x67AA => Some(b(it.flags.contains(ex_store::Flags::ASSOCIATED))),
            0x0E1B => Some(b(self.has_attachments(env).await)),
            0x0E07 => Some(i(self.message_flags(env).await)),
            0x0E21 => None,
            _ => None,
        };
        if computed.is_some() {
            return computed;
        }
        // 2. Flag-derived properties, unless the client stored its own value.
        let it = &self.item;
        match idn {
            // The state is in the index bits (`Flags::FLAGGED`, `Flags::FLAG_COMPLETE`), which IMAP, EAS and EWS write too.
            // A message nobody flagged has no PidTagFlagStatus (lab: ecNotFound). A value of 0 makes a Cached Mode client
            // take it for the server's state and drop a flag it set offline.
            id::FLAG_STATUS => {
                let status = it.flags.follow_up_status();
                return (status != 0).then(|| i(status));
            }
            id::ICON_INDEX => {
                if let Some(v) = self.overlay.get(&idn) {
                    return Some(v.clone());
                }
                // A recorded verb (`Store::set_last_verb`: EWS, ActiveSync) names the icon (`ReplyForwardStatus`: 261 for a reply
                // and reply all, 262 for a forward); a forward also carries the Answered flag, so the verb comes first.
                if let Some(PropValue::I32(v)) = self.overlay.get(&id::LAST_VERB) {
                    match v {
                        102 | 103 => return Some(i(261)),
                        104 => return Some(i(262)),
                        _ => {}
                    }
                }
                return if it.flags.contains(ex_store::Flags::ANSWERED) {
                    Some(i(261))
                } else if it.flags.contains(ex_store::Flags::FORWARDED) {
                    Some(i(262))
                } else {
                    None
                };
            }
            id::LAST_VERB => {
                if let Some(v) = self.overlay.get(&idn) {
                    return Some(v.clone());
                }
                return if it.flags.contains(ex_store::Flags::ANSWERED) {
                    Some(i(102))
                } else if it.flags.contains(ex_store::Flags::FORWARDED) {
                    Some(i(104))
                } else {
                    None
                };
            }
            _ => {}
        }
        // Categories live in the keyword list shared with IMAP.
        if let Some(def) = env.named.def_of(idn)
            // By name: a `const` definition has no single address, so a pointer comparison depends on the optimizer.
            && def.canonical == keywords_def().canonical
        {
            let list: Vec<String> = self.categories().cloned().collect();
            if !list.is_empty() {
                return Some(PropValue::MvUnicode(list));
            }
            // An appointment, contact or task another protocol stored may have them in its model only.
            if self.is_mime() {
                return None;
            }
        }
        // An encrypted message keeps its type in the Internet headers set (lab: tests/live/smime_probe.py).
        if idn >= 0x8000 && self.is_mime() && env.named.id_of(&crate::named_defs::NAME_CONTENT_TYPE) == Some(idn) {
            let declared = self.doc(env).await.and_then(|d| d.smime.clone()).filter(|c| !c.is_empty()).map(PropValue::Unicode);
            return declared.or_else(|| self.overlay.get(&idn).cloned());
        }
        if idn == 0x3FFD {
            return Some(i(1252));
        }
        // 3. Content.
        if self.is_mime() {
            if let Some(v) = self.mime_prop(env, tag).await {
                return Some(v);
            }
            // The meeting properties of a meeting message (the calendar part is converted to properties).
            if ex_assist::meeting::is_meeting_class(&self.item.item_class) {
                self.ensure_names(env).await;
                if let Some(v) = self.pim_map(&env.named).get(&idn) {
                    return Some(v.clone());
                }
            }
        } else {
            self.ensure_names(env).await;
            let m = self.pim_map(&env.named);
            // A list a client saved keeps its members in the overlay (the client's own entry ids).
            // Properties the projection only defaults (`pim::client_may_own`) are the client's when it wrote them.
            let client_owned = self.overlay.contains_key(&idn) && (pim::is_dist_list(&self.item.item_class) || env.named.def_of(idn).is_some_and(pim::client_may_own));
            if let Some(v) = m.get(&idn).filter(|_| !client_owned) {
                return Some(v.clone());
            }
            if idn == 0x3FDE {
                let ascii = [0x1013u16, 0x1000].iter().all(|id| match m.get(id).or_else(|| self.overlay.get(id)) {
                    Some(PropValue::Binary(b)) => b.is_ascii(),
                    Some(PropValue::Unicode(t)) => t.is_ascii(),
                    _ => true,
                });
                return Some(i(if ascii { 20127 } else { 65001 }));
            }
            if let Some(v) = self.non_mime_defaults(env, idn) {
                return Some(v);
            }
        }
        // 4. Whatever the client stored.
        self.overlay.get(&idn).cloned()
    }

    /// `ConversationIdHelpers.FabricateConversationId`: no id for an associated message or a class the conversation
    /// view leaves out; without index tracking the hash of the conversation topic (a contact or distribution list:
    /// a hash of a fixed salt and its document id); with tracking the GUID inside the conversation index.
    fn conversation_id(&self) -> Option<Vec<u8>> {
        use md5::{Digest, Md5};
        let it = &self.item;
        if it.flags.contains(ex_store::Flags::ASSOCIATED) {
            return None;
        }
        let class_is = |c: &str| it.item_class.len() >= c.len() && it.item_class[..c.len()].eq_ignore_ascii_case(c) && (it.item_class.len() == c.len() || it.item_class.as_bytes()[c.len()] == b'.');
        if ["IPM.Appointment", "IPM.Activity", "IPM.Organization", "IPM.ContentClassDef", "IPM.Microsoft.ScheduleData.FreeBusy", "IPM.InkNotes"].iter().any(|c| class_is(c)) {
            return None;
        }
        let tracking = matches!(self.overlay.get(&0x3016), Some(PropValue::Bool(true)));
        if !tracking {
            if class_is("IPM.Contact") || class_is("IPM.DistList") {
                // ContactConversationIdSalt = Guid(928611694, -11142, 19143, 165, 69, 2, 127, 102, 140, 2, 116).ToByteArray().
                let mut buf = Vec::with_capacity(20);
                buf.extend_from_slice(&928_611_694u32.to_le_bytes());
                buf.extend_from_slice(&((-11142i16) as u16).to_le_bytes());
                buf.extend_from_slice(&19143u16.to_le_bytes());
                buf.extend_from_slice(&[165, 69, 2, 127, 102, 140, 2, 116]);
                buf.extend_from_slice(&(it.id as i32).to_le_bytes());
                return Some(Md5::digest(&buf).to_vec());
            }
            return Some(ex_store::conversation::id(&it.subject).to_vec());
        }
        let index = match self.overlay.get(&0x0071) {
            Some(PropValue::Binary(b)) => Some(b.as_slice()),
            _ => it.conv_index.as_deref(),
        }?;
        (index.len() >= 22).then(|| index[6..22].to_vec())
    }

    fn non_mime_defaults(&self, env: &Env, id: u16) -> Option<PropValue> {
        let it = &self.item;
        Some(match id {
            // A message without a subject has no PidTagSubject (the lab answers ecNotFound).
            0x0037 | 0x0E1D | 0x0070 if it.subject.is_empty() => return None,
            0x0070 => s(ex_store::conversation::topic(&it.subject)),
            0x0037 | 0x0E1D => s(it.subject.clone()),
            0x003D => s(""),
            0x5D01 | 0x0C1F | 0x0065 => s(env.identity.address.clone()),
            0x0C1A | 0x0042 => s(env.identity.display_name.clone()),
            0x0C1E | 0x0064 => s("SMTP"),
            _ => return None,
        })
    }

    async fn mime_prop(&mut self, env: &Env, tag: PropTag) -> Option<PropValue> {
        let idn = tag.id();
        // Properties answerable from the summary alone do not need the file.
        // The summary keeps only the address of the From header, so display names need the file.
        let sender_ids = matches!(idn, 0x0C1A | 0x0042 | 0x0C19 | 0x0041 | 0x5D0B);
        let from_has_name = !pv::first_address(&self.item.from_addr).0.is_empty();
        let summary_only = matches!(idn, 0x0037 | 0x0E1D | 0x003D | 0x0070 | 0x0C1F | 0x0065 | 0x5D01 | 0x5D02 | 0x0C1E | 0x0064 | 0x0C1D | 0x003B) || (sender_ids && from_has_name);
        let doc = if summary_only { None } else { self.doc(env).await };
        let it = &self.item;
        let from = {
            let (n, a) = pv::first_address(&it.from_addr);
            match &doc {
                Some(d) => d.from.clone().unwrap_or(Person { name: n, email: a }),
                None => Person { name: n, email: a },
            }
        };
        let no_sender = it.flags.contains(ex_store::Flags::DRAFT) && it.props.get(NO_SENDER_KEY).and_then(|v| v.as_bool()) == Some(true);
        match idn {
            0x0C1A | 0x0042 | 0x0C1F | 0x0065 | 0x5D01 | 0x5D02 | 0x0C1E | 0x0064 | 0x0C19 | 0x0041 | 0x0C1D | 0x003B | 0x5D0B if no_sender => None,
            0x0037 | 0x0E1D | 0x0070 if it.subject.is_empty() => None,
            0x0037 => Some(s(it.subject.clone())),
            0x003D => Some(s(pv::split_subject(&it.subject).0)),
            0x0E1D | 0x0070 => Some(s(pv::split_subject(&it.subject).1)),
            0x0C1A | 0x0042 | 0x0C1F | 0x0065 | 0x5D01 | 0x5D02 | 0x0C1E | 0x0064 | 0x0C19 | 0x0041 | 0x0C1D | 0x003B => person_props(idn, &from, env),
            0x0E04 => match &doc {
                Some(d) => Some(s(display_list(&d.to))),
                None => {
                    let names: Vec<String> = it.to_addrs.split(',').map(pv::split_address).filter(|(n, a)| !n.is_empty() || !a.is_empty()).map(|(n, a)| if n.is_empty() { a } else { n }).collect();
                    Some(s(names.join("; ")))
                }
            },
            _ => {
                let doc = doc?;
                match idn {
                    0x0E03 => Some(s(display_list(&doc.cc))),
                    0x0E02 => Some(s(display_list(&doc.bcc))),
                    // A message nobody gave a body has none (the lab answers ecNotFound for all three bodies).
                    0x1000 => doc.text.clone().filter(|t| !t.is_empty() || doc.html.is_some()).map(s).or_else(|| doc.html.as_deref().map(|h| s(strip_html(h)))),
                    // Line breaks survive the MIME round trip as LF; a MAPI client sees the canonical CRLF form.
                    0x1013 => doc.html.as_deref().map(|h| h.replace("\r\n", "\n").replace('\n', "\r\n")).map(|h| if tag.ptype() == pt::UNICODE { s(h) } else { PropValue::Binary(h.into_bytes()) }),
                    id::NATIVE_BODY => Some(i(if doc.html.is_some() {
                        3
                    } else if doc.text.as_ref().is_some_and(|t| !t.is_empty()) {
                        1
                    } else {
                        0
                    })),
                    0x3FDE => Some(i(if doc.text.as_deref().unwrap_or_default().is_ascii() && doc.html.as_deref().unwrap_or_default().is_ascii() { 20127 } else { 65001 })),
                    0x0017 => Some(i(i32::from(doc.importance.unwrap_or(1)))),
                    0x0036 => Some(i(i32::from(doc.sensitivity.unwrap_or(0)))),
                    0x0026 => Some(i(match doc.importance {
                        Some(2) => 1,
                        Some(0) => -1,
                        _ => 0,
                    })),
                    0x1035 => doc.message_id.as_ref().map(|m| s(format!("<{m}>"))),
                    0x004F if !doc.reply_to.is_empty() => Some(PropValue::Binary(pv::flat_entry_list(
                        &doc.reply_to.iter().map(|p| pv::one_off_entry_id(p.display(), "SMTP", &p.email)).collect::<Vec<_>>(),
                    ))),
                    0x0050 if !doc.reply_to.is_empty() => Some(s(doc.reply_to.iter().map(|p| p.display()).collect::<Vec<_>>().join(";"))),
                    0x1042 => doc.in_reply_to.clone().map(s),
                    0x1039 => doc.references.clone().map(s),
                    0x007D => Some(s(doc.headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect::<String>())),
                    0x0029 => Some(b(doc.read_receipt_to.is_some())),
                    0x0057 => Some(b(doc.to.iter().any(|p| p.email.eq_ignore_ascii_case(&env.identity.address)))),
                    0x0058 => Some(b(doc.cc.iter().any(|p| p.email.eq_ignore_ascii_case(&env.identity.address)))),
                    0x0059 => Some(b(doc.to.iter().chain(doc.cc.iter()).any(|p| p.email.eq_ignore_ascii_case(&env.identity.address)))),
                    0x0039 | 0x0E06 => None,
                    _ => None,
                }
            }
        }
    }

    /// Every property id this message currently has (GetPropertiesList / GetPropertiesAll).
    pub async fn tags(&mut self, env: &Env) -> Vec<PropTag> {
        let mut ids: Vec<PropTag> = vec![
            t::ENTRY_ID, t::MID, t::PARENT_FOLDER_ID, t::PARENT_ENTRY_ID, t::RECORD_KEY, t::INSTANCE_KEY, t::OBJECT_TYPE, t::MESSAGE_CLASS, t::MESSAGE_SIZE, t::MESSAGE_DELIVERY_TIME,
            t::CREATION_TIME, t::LAST_MODIFICATION_TIME, t::CHANGE_KEY, t::PREDECESSOR_CHANGE_LIST, t::SOURCE_KEY, t::ACCESS, t::ACCESS_LEVEL, t::READ, t::HAS_ATTACHMENTS, t::MESSAGE_FLAGS,
            t::SUBJECT, t::NORMALIZED_SUBJECT, t::SUBJECT_PREFIX, t::CONVERSATION_TOPIC, t::CONVERSATION_INDEX,
        ];
        if self.get_raw(env, t::PARENT_DISPLAY).await.is_some() {
            ids.push(t::PARENT_DISPLAY);
        }
        if self.conversation_id().is_some() {
            ids.push(t::CONVERSATION_ID);
        }
        // These are stored properties of the message (`PropertySchemaPopulation` default mappings, e.g.
        // FlagStatus) or ones `MapiMessage.InternalGetAllProperties` adds, so the list holds each that has a value. Here
        // they come from the item row, its flag bits or its content. A Cached Mode client replaces its copy with the
        // list a download sends: what is left out is gone there.
        for (id, ptype) in DERIVED {
            let tag = PropTag::new(id, ptype);
            if self.get_raw(env, tag).await.is_some() {
                ids.push(tag);
            }
        }
        // The sender of an appointment without a message file (`non_mime_defaults`).
        if !self.is_mime() && pim::kind_of(&self.item.item_class) == Some(pim::Kind::Appointment) {
            ids.extend([t::SENDER_NAME, t::SENDER_EMAIL_ADDRESS, t::SENDER_ADDRESS_TYPE, t::SENDER_SMTP_ADDRESS, t::SENT_REPRESENTING_NAME, t::SENT_REPRESENTING_EMAIL_ADDRESS, t::SENT_REPRESENTING_ADDRESS_TYPE, t::SENT_REPRESENTING_SMTP_ADDRESS]);
        }
        if self.is_mime() {
            let doc = self.doc(env).await;
            // A Cached Mode client copies the message with this list, and Outlook builds a reply's
            // recipient from the sent-representing set: a name alone is an unresolved recipient.
            ids.extend([
                t::SENDER_NAME, t::SENDER_EMAIL_ADDRESS, t::SENDER_ADDRESS_TYPE, t::SENDER_ENTRY_ID, t::SENDER_SEARCH_KEY, t::SENDER_SMTP_ADDRESS,
                t::SENT_REPRESENTING_NAME, t::SENT_REPRESENTING_EMAIL_ADDRESS, t::SENT_REPRESENTING_ADDRESS_TYPE, t::SENT_REPRESENTING_ENTRY_ID,
                t::SENT_REPRESENTING_SEARCH_KEY, t::SENT_REPRESENTING_SMTP_ADDRESS, t::DISPLAY_TO, t::IMPORTANCE, t::SENSITIVITY, t::NATIVE_BODY,
                // The lab's received mail carries these too: the headers (Outlook's "Internet headers", and the references of a
                // reply) and whether the mailbox is addressed.
                t::TRANSPORT_MESSAGE_HEADERS, t::IN_REPLY_TO_ID, t::INTERNET_REFERENCES, t::MESSAGE_TO_ME, t::MESSAGE_CC_ME, t::MESSAGE_RECIPIENT_ME,
            ]);
            if doc.as_ref().is_some_and(|d| !d.reply_to.is_empty()) {
                ids.extend([t::REPLY_RECIPIENT_ENTRIES, t::REPLY_RECIPIENT_NAMES]);
            }
            if doc.is_some_and(|d| d.message_id.is_some()) {
                ids.push(t::INTERNET_MESSAGE_ID);
            }
            if ex_assist::meeting::is_meeting_class(&self.item.item_class) {
                self.ensure_names(env).await;
                let m = self.pim_map(&env.named);
                for (id, v) in m.iter() {
                    ids.push(PropTag::new(*id, v.ptype()));
                }
            }
        } else {
            self.ensure_names(env).await;
            let m = self.pim_map(&env.named);
            for (id, v) in m.iter() {
                ids.push(PropTag::new(*id, v.ptype()));
            }
        }
        // Every message lists its body properties (the plain text, RTF and HTML bodies, RtfInSync); the ones
        // that are not the native body come back as errors (`BodyHelper.FixupProperties`).
        ids.extend([t::BODY, t::RTF_COMPRESSED, t::HTML, t::RTF_IN_SYNC]);
        // The code page the HTML body's bytes are in. A Cached Mode client that does not get it reads them in the code page of
        // the PC.
        ids.extend([t::INTERNET_CODEPAGE, t::MESSAGE_CODEPAGE]);
        // The submit time is kept in the item row (`sent_at`), not among the stored properties: a sent or received
        // message lists it (Outlook in Cached Mode sorts and groups Sent Items by it).
        if self.item.sent_at.is_some() {
            ids.push(t::CLIENT_SUBMIT_TIME);
        }
        if dumpster_folder_of(env, self.item.folder_id).is_some() {
            ids.push(t::DELETED_ON);
        }
        // The categories are a stored property of the item (`InternalSchema.Categories`, PS_PUBLIC_STRINGS
        // "Keywords"), whoever set them: MapiMessage.InternalGetAllProperties lists it and a download carries it.
        if self.categories().next().is_some()
            && let Some(Some(id)) = env.named.ids_for(env.store(), env.account(), &[keywords_def().key()], true).await.first()
        {
            ids.push(PropTag::new(*id, pt::UNICODE | pt::MV));
        }
        for (id, v) in &self.overlay {
            ids.push(PropTag::new(*id, v.ptype()));
        }
        let mut seen = std::collections::HashSet::new();
        ids.retain(|t| seen.insert(t.id()));
        ids
    }

    /// The item's keywords without those the other protocols keep their flags in (`$Forwarded`, `\Seen`, ...).
    fn categories(&self) -> impl Iterator<Item = &String> {
        self.item.keywords.iter().filter(|k| !is_protocol_keyword(k))
    }
}

/// Priority, read receipt asked, DisplayBcc, DisplayCc, DisplayTo, MessageStatus, the time the message was delivered
/// or renewed, IconIndex, LastVerbExecuted, FlagStatus and the search key.
const DERIVED: [(u16, u16); 11] = [
    (0x0026, pt::LONG), (0x0029, pt::BOOLEAN), (0x0E02, pt::UNICODE), (0x0E03, pt::UNICODE), (0x0E04, pt::UNICODE), (0x0E17, pt::LONG),
    (0x0F02, pt::SYSTIME), (id::ICON_INDEX, pt::LONG), (id::LAST_VERB, pt::LONG), (id::FLAG_STATUS, pt::LONG), (0x300B, pt::BINARY),
];

fn display_list(l: &[Person]) -> String {
    l.iter().map(|p| p.display().to_owned()).collect::<Vec<_>>().join("; ")
}

/// A crude text rendition of HTML for clients that ask for PR_BODY of an HTML-only message.
pub fn strip_html(h: &str) -> String {
    let mut out = String::with_capacity(h.len() / 2);
    let mut in_tag = false;
    let mut skip_until: Option<&str> = None;
    let lower = h.to_ascii_lowercase();
    let mut idx = 0;
    for (pos, c) in h.char_indices() {
        if pos < idx {
            continue;
        }
        if let Some(end) = skip_until {
            if lower[pos..].starts_with(end) {
                skip_until = None;
                in_tag = false;
                idx = pos + end.len();
            }
            continue;
        }
        match c {
            '<' => {
                // Comments (Word's <!--[if gte mso 9]><xml>...) and the head are not text (Exchange's HTML-to-text keeps
                // neither); Outlook's HTML bodies carry Word settings there.
                if lower[pos..].starts_with("<!--") {
                    skip_until = Some("-->");
                } else if lower[pos..].starts_with("<head>") || lower[pos..].starts_with("<head ") {
                    skip_until = Some("</head>");
                } else if lower[pos..].starts_with("<style") {
                    skip_until = Some("</style>");
                } else if lower[pos..].starts_with("<script") {
                    skip_until = Some("</script>");
                } else if lower[pos..].starts_with("<br") || lower[pos..].starts_with("</p") || lower[pos..].starts_with("</div") {
                    out.push_str("\r\n");
                }
                in_tag = true;
            }
            '>' if in_tag => in_tag = false,
            _ if in_tag => {}
            c => out.push(c),
        }
    }
    out.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&")
}

// ---- folders -------------------------------------------------------------------------------------------------

pub struct FolderView {
    pub folder: Folder,
    pub overlay: PropMap,
    counts: Option<FolderCounts>,
    assoc: Option<i64>,
    ics: Option<ex_store::IcsMeta>,
}

impl FolderView {
    pub fn new(folder: Folder, overlay: PropMap) -> Self {
        Self { folder, overlay, counts: None, assoc: None, ics: None }
    }

    async fn counts(&mut self, env: &Env) -> FolderCounts {
        if self.counts.is_none() {
            // Public folder unread counts are per user (`PidTagContentUnreadCount` with per-user tracking).
            let counts = if env.folders.search(self.folder.id).is_some() {
                // A search folder counts its results (the aggregate counts of the search folder's base view).
                let found = crate::search::results(env, self.folder.id).await;
                Ok(FolderCounts {
                    total: found.len() as i64,
                    unread: found.iter().filter(|i| !i.item.flags.contains(ex_store::Flags::SEEN)).count() as i64,
                    size: {
                        let ids: Vec<i64> = found.iter().map(|i| i.item.id).collect();
                        let sizes = env.store().message_sizes(env.account(), &ids).await.unwrap_or_default();
                        found.iter().map(|i| sizes.get(&i.item.id).copied().unwrap_or(i.item.size)).sum()
                    },
                })
            } else if env.public {
                env.store().public_folder_counts(env.access.user, self.folder.id).await
            } else {
                match env.store().folder_counts(env.account(), self.folder.id).await {
                    Ok(mut c) => {
                        c.size = env.store().folder_message_size(env.account(), self.folder.id).await.unwrap_or(c.size);
                        Ok(c)
                    }
                    e => e,
                }
            };
            self.counts = Some(counts.unwrap_or(FolderCounts { total: 0, unread: 0, size: 0 }));
        }
        self.counts.unwrap_or(FolderCounts { total: 0, unread: 0, size: 0 })
    }

    pub async fn get(&mut self, env: &Env, tag: PropTag) -> Option<PropValue> {
        let v = self.get_raw(env, tag).await?;
        pv::coerce(&v, tag, env.cpid)
    }

    /// Supplies the ICS identity when the caller already has it (a sync download).
    pub fn set_ics(&mut self, meta: ex_store::IcsMeta) {
        self.ics = Some(meta);
    }

    async fn get_raw(&mut self, env: &Env, tag: PropTag) -> Option<PropValue> {
        let idn = tag.id();
        if self.ics.is_none() && matches!(idn, 0x65E0..=0x65E3 | 0x6748 | 0x3007 | 0x3008 | 0x670A | 0x670B | 0x3FD6 | 0x4082) {
            self.ics = Some(env.store().folder_ics(env.account(), self.folder.id).await.map(|f| f.meta).unwrap_or_default());
        }
        let parent_src = if matches!(idn, 0x65E1 | 0x6749) {
            match self.folder.parent_id {
                Some(p) => env.store().folder_ics(env.account(), p).await.ok().and_then(|f| f.meta.src_key),
                None => None,
            }
        } else {
            None
        };
        let ics = self.ics.clone().unwrap_or_default();
        let f = &self.folder;
        let ident = &env.identity;
        let role = f.role();
        let is_ipm_root = role == Some(FolderRole::MsgFolderRoot);
        let is_root = role == Some(FolderRole::Root);
        let is_inbox = role == Some(FolderRole::Inbox);
        let entry = |r: FolderRole| env.role_entry_id(r).map(PropValue::Binary);
        // The values
        // computed below are the ones of a fresh mailbox and apply only while nothing is stored.
        if matches!(idn, 0x10F4 | 0x35E9 | 0x35EA | 0x35EF | 0x35FD | 0x35FF | 0x36D0..=0x36D4 | 0x36D7 | 0x36D8 | 0x36D9 | 0x36E4 | 0x36F0 | 0x3FFF)
            && let Some(v) = self.overlay.get(&idn)
        {
            return Some(v.clone());
        }
        let v = match idn {
            // A folder a client created with an id of its reserved range keeps that id (ids::client_alias).
            0x6748 => PropValue::I64(crate::ids::client_alias(&ident.repl_guid, ics.src_key.as_deref()).unwrap_or_else(|| fid_for_folder_row(f.id)).raw() as i64),
            0x6749 => PropValue::I64(crate::ids::client_alias(&ident.repl_guid, parent_src.as_deref()).unwrap_or_else(|| fid_for_folder_row(f.parent_id.unwrap_or(f.id))).raw() as i64),
            0x0FFF => PropValue::Binary(env.folder_entry_id(f.id)),
            0x0E09 => PropValue::Binary(env.folder_entry_id(f.parent_id.unwrap_or(f.id))),
            0x0FF9 => PropValue::Binary(ident.mailbox_guid.as_bytes().to_vec()),
            0x0FFA => PropValue::Binary(ident.mailbox_guid.as_bytes().to_vec()),
            0x0FFB => PropValue::Binary(ident.store_entry_id()),
            0x0FF6 => PropValue::Binary((f.id as u32).to_le_bytes().to_vec()),
            0x0FFE => i(OBJECT_FOLDER),
            // The root folder has no name and no container class (the lab: `PidTagDisplayName` is empty there).
            0x3001 if is_root => s(""),
            0x3001 => s(f.display_name.clone()),
            // Lab: the Recoverable Items folders have no container class (PidTagContainerClass is ecNotFound).
            0x3613 if is_root || is_ipm_root || role == Some(FolderRole::ConversationHistory) || f.folder_class.is_empty() || dumpster_folder_of(env, f.id).is_some() => return self.overlay.get(&idn).cloned(),
            0x3613 => s(f.folder_class.clone()),
            0x3601 => i(if is_root {
                0
            } else if f.special.as_deref() == Some("spoolerqueue") || f.is_search() {
                2
            } else {
                1
            }),
            0x66A8 => {
                let mut v = 0;
                if is_ipm_root || env.folders.role(FolderRole::MsgFolderRoot).is_some_and(|r| env.folders.is_descendant_of(f.id, r)) {
                    v |= 1;
                }
                if f.special.as_deref() == Some("spoolerqueue") || f.is_search() {
                    v |= 2;
                } else if !is_root {
                    v |= 4;
                }
                i(v)
            }
            0x3602 => i(self.counts(env).await.total.clamp(0, i32::MAX as i64) as i32),
            0x3603 => i(self.counts(env).await.unread.clamp(0, i32::MAX as i64) as i32),
            id::ASSOC_CONTENT_COUNT => {
                if self.assoc.is_none() {
                    self.assoc = Some(env.store().folder_counts_filtered(env.account(), f.id, true).await.map(|c| c.total).unwrap_or(0));
                }
                i(self.assoc.unwrap_or(0).clamp(0, i32::MAX as i64) as i32)
            }
            0x360A => b(env.folders.has_children(f.id)),
            0x0E08 => PropValue::I64(self.counts(env).await.size),
            // Computed from the rights of the logon.
            0x0FF4 => i(crate::rights::mapi_folder_access(env.folder_rights(f.id))),
            0x0FF7 => i(1),
            // The free/busy rights are not security descriptor rights: they are not part of PidTagRights (the owner has 0x7FB).
            0x6639 => i((env.folder_rights(f.id) & 0x7FB) as i32),
            0x3007 | 0x3008 => {
                let fallback = chrono::DateTime::from_timestamp(f.uid_validity.clamp(0, i64::from(u32::MAX)), 0).unwrap_or_default();
                stored_time(if idn == 0x3007 { ics.created_ms } else { ics.modified_ms }, fallback)
            }
            // Cached-mode Outlook watches it in its hierarchy table to know which folder to synchronize.
            0x670A => {
                let fallback = chrono::DateTime::from_timestamp(f.uid_validity.clamp(0, i64::from(u32::MAX)), 0).unwrap_or_default();
                stored_time(ics.commit_ms.max(ics.modified_ms), fallback)
            }
            0x670B => i(ics.deleted_total.clamp(0, i64::from(i32::MAX)) as i32),
            // The stored folder properties a hierarchy download sends (lab): the folder's internet article id,
            // PidTagCreatorSid (empty), the system/read-only attributes, the comment, the NT security descriptor time, the
            // design/secure-origination flags and PidTagHierRev.
            0x0E23 => i(f.id.clamp(1, i64::from(i32::MAX)) as i32),
            0x0E58 => PropValue::Binary(Vec::new()),
            0x10F5 | 0x10F6 | 0x3FE4 | 0x3FE5 => b(false),
            0x3004 => return Some(self.overlay.get(&idn).cloned().unwrap_or_else(|| s(""))),
            0x3FD6 | 0x4082 => {
                let fallback = chrono::DateTime::from_timestamp(f.uid_validity.clamp(0, i64::from(u32::MAX)), 0).unwrap_or_default();
                stored_time(ics.modified_ms, fallback)
            }
            0x65E2 => PropValue::Binary(crate::ics::change_key_of(&ident.repl_guid, &ics, f.modseq)),
            0x65E3 => PropValue::Binary(crate::ics::pcl_of(&ident.repl_guid, &ics, f.modseq)),
            0x65E0 => PropValue::Binary(ics.src_key.clone().unwrap_or_else(|| pv::xid(&ident.repl_guid, fid_for_folder_row(f.id).globcnt))),
            0x65E1 => PropValue::Binary(parent_src.unwrap_or_else(|| pv::xid(&ident.repl_guid, fid_for_folder_row(f.parent_id.unwrap_or(f.id)).globcnt))),
            0x67A4 => PropValue::I64(cn_value(f.modseq)),
            0x663E => i(f.modseq.clamp(0, i32::MAX as i64) as i32),
            // Lab: the Recoverable Items folders are not hidden for a client (PidTagAttributeHidden false).
            // Only some of the internal folders have the attribute (lab: Yammer, Files, Recipient Cache, ...; not the
            // system folders of the root such as Common Views or GraphStore): `ex_store::special_attr_hidden`.
            0x10F4 => b(f.hidden
                && role != Some(FolderRole::ConversationHistory)
                && !f.is_search()
                && dumpster_folder_of(env, f.id).is_none()
                && f.special.as_deref().is_none_or(ex_store::special_attr_hidden)),
            0x3005 => i(env.folders.depth(f.id).saturating_sub(1).max(1) as i32),
            // The property exists only on folders that have had rules (`MapiFolder.ModifyRules` sets HasRules after an add).
            0x663A => {
                let has = env.store().rules(env.account(), f.id).await.is_ok_and(|r| !r.is_empty());
                if !has {
                    return None;
                }
                b(true)
            }
            // Well-known folder pointers (MS-OXOSFLD) as the lab has them: on the root and the Inbox only (the IPM subtree has none,
            // and the store-level pointers 0x35E0..0x35E7 are not folder properties).
            0x36D0 if is_root || is_inbox => entry(FolderRole::Calendar)?,
            0x36D1 if is_root || is_inbox => entry(FolderRole::Contacts)?,
            0x36D2 if is_root || is_inbox => entry(FolderRole::Journal)?,
            0x36D3 if is_root || is_inbox => entry(FolderRole::Notes)?,
            0x36D4 if is_root || is_inbox => entry(FolderRole::Tasks)?,
            0x36D7 if is_root || is_inbox => entry(FolderRole::Drafts)?,
            // The Archive folder is `CanCreate | AlwaysDeferInitialization` (DefaultFoldersCatalog): it exists, and its
            // pointer is stamped, only once a client has created it (the lab's Inbox has no PidTagIpmArchiveEntryId).
            0x35FF if is_root || is_inbox => {
                let archive = env.folders.role(FolderRole::Archive)?;
                if env.folders.get(archive)?.hidden {
                    return None;
                }
                entry(FolderRole::Archive)?
            }
            // The Inbox pointers DefaultFolderManager stamps for the default folders (`LocationEntryIdStrategy` on
            // InternalSchema.CommunicatorHistoryFolderEntryId, SyncRootFolderEntryId, SharingFolderEntryId,
            // SystemFolderEntryId; the lab has them on the Inbox).
            0x35E9 if is_inbox => entry(FolderRole::ConversationHistory)?,
            0x35EA if is_inbox => PropValue::Binary(env.special_entry_id("syncroot")?),
            0x35EF if is_inbox => PropValue::Binary(env.special_entry_id("sharing")?),
            0x35FD if is_inbox => PropValue::Binary(env.special_entry_id("system")?),
            // PidTagFreeBusyEntryIds: `Ex12MultivalueEntryIdNoMoveStampStrategy(FreeBusyEntryIds, 3)`: the Freebusy Data folder
            // is element 3 (lab: root and Inbox; element 1 is the free/busy message, which this server has no copy of).
            0x36E4 if is_root || is_inbox => PropValue::MvBinary(vec![vec![], vec![], vec![], env.special_entry_id("freebusydata")?]),
            // PidTagDefaultFoldersLocaleId (`DefaultFolderManager.Localize` stamps the culture of the default folder names:
            // en-US, 1033) and PidTagRulesSize (no rules are stored: 0); lab: Inbox.
            0x36F0 if is_inbox => i(1033),
            0x3FFF if is_inbox => i(0),
            // PidTagAdditionalRenEntryIds (lab: identical on the root and the Inbox): conflicts, sync issues, local failures and
            // server failures are not set in a fresh mailbox (empty entries), the junk email folder is entry 4 and entry 5 is
            // the junk move stamp.
            0x36D8 if is_root || is_inbox => {
                let junk = env.role_entry_id(FolderRole::JunkEmail)?;
                let stamp = junk_move_stamp(&junk).to_le_bytes().to_vec();
                PropValue::MvBinary(vec![vec![], vec![], vec![], vec![], junk, stamp])
            }
            // PidTagAdditionalRenEntryIdsEx: the Ex12 folder pointers (`Ex12RenEntryIdStrategy` over
            // `InternalSchema.AdditionalRenEntryIdsEx`). One block per default folder that exists and was created through the
            // default folder manager: persist id, block size, then element 1 (entry id) with its length. The lab value is three
            // 54-byte blocks (46-byte folder entry ids), To-Do Search (0x8004) first. `Ex12ExRenEntryParser.InsertEntryBlock`
            // prepends every new block, so the folder created last is first; Conversation Action Settings (0x8006) and
            // XrmProjects (0x800E) are created at logon in that order (`DefaultFoldersCatalog`: CreateIfMissing), the To-Do
            // Search (0x8004) later (Reminders assistant/Outlook, AlwaysDeferInitialization). The blocks are only written, never
            // terminated: `Ex12ExRenEntryParser.ToBytes` is the blob as it stands.
            0x36D9 if is_root || is_inbox => {
                // DefaultFolderType.ToDoSearch: the search folder named "To-Do Search" (CanNotLocalize; EWS `todo_search_folder`).
                let todo = env.folders.by_id.values().filter(|f| f.is_search() && f.display_name.eq_ignore_ascii_case("To-Do Search")).map(|f| f.id).min();
                let blocks = [(0x8004u16, todo), (0x800Eu16, env.folders.special("xrmprojects")), (0x8006u16, env.folders.special("convactionsettings"))];
                let mut out = Vec::new();
                for (persist, folder) in blocks {
                    let Some(folder) = folder else { continue };
                    let e = env.folder_entry_id(folder);
                    out.extend_from_slice(&persist.to_le_bytes());
                    out.extend_from_slice(&((e.len() + 4) as u16).to_le_bytes());
                    out.extend_from_slice(&1u16.to_le_bytes());
                    out.extend_from_slice(&(e.len() as u16).to_le_bytes());
                    out.extend_from_slice(&e);
                }
                if out.is_empty() {
                    return None;
                }
                PropValue::Binary(out)
            }
            _ => return self.overlay.get(&idn).cloned(),
        };
        Some(v)
    }

    pub async fn tags(&mut self, env: &Env) -> Vec<PropTag> {
        let mut v = vec![
            t::FOLDER_ID, t::PARENT_FOLDER_ID, t::ENTRY_ID, t::PARENT_ENTRY_ID, t::RECORD_KEY, t::STORE_ENTRY_ID, t::OBJECT_TYPE, t::DISPLAY_NAME, t::CONTAINER_CLASS, t::FOLDER_TYPE,
            t::CONTENT_COUNT, t::CONTENT_UNREAD_COUNT, t::SUBFOLDERS, t::ACCESS, t::ACCESS_LEVEL, t::RIGHTS, t::CREATION_TIME, t::LAST_MODIFICATION_TIME, t::CHANGE_KEY, t::PREDECESSOR_CHANGE_LIST,
            t::SOURCE_KEY, t::PARENT_SOURCE_KEY, t::ATTRIBUTE_HIDDEN, t::HAS_RULES,
        ];
        let _ = env;
        for (id, val) in &self.overlay {
            v.push(PropTag::new(*id, val.ptype()));
        }
        let mut seen = std::collections::HashSet::new();
        v.retain(|t| seen.insert(t.id()));
        v
    }
}

/// PidTagChangeNumber of a change number: the id form, local replica id plus GLOBCNT, read as a little-endian integer.
pub fn cn_value(cn: i64) -> i64 {
    StoreId::new(crate::ids::LOCAL_REPLID, cn.max(0) as u64).raw() as i64
}

// ---- attachments ---------------------------------------------------------------------------------------------

/// Value of an attachment property (attachment table columns and OpenAttachment objects).
pub fn attach_prop(num: u32, a: &Att, extra: &PropMap, tag: PropTag, cpid: u32) -> Option<PropValue> {
    if pim::is_exception_attachment(a) {
        // The embedded message of an exception has no file name, type or content (lab).
        let v = match tag.id() {
            0x0E21 => i(num as i32),
            0x3705 => i(5),
            0x0FFE => return None,
            id => extra.get(&id)?.clone(),
        };
        return pv::coerce(&v, tag, cpid);
    }
    let ext = std::path::Path::new(&a.name).extension().map(|e| format!(".{}", e.to_string_lossy()));
    // MIME file name; PromoteAttachedMessage names an attached message without one after its subject.
    let file_name = || (!a.name.is_empty()).then(|| s(a.name.clone()));
    let v = match tag.id() {
        0x0E21 => i(num as i32),
        0x0FFE => i(OBJECT_ATTACH),
        0x3707 | 0x3704 => file_name()?,
        0x3001 if a.is_message && a.name.is_empty() => s(attached_message_subject(&a.data).filter(|t| !t.is_empty())?),
        0x3001 => file_name()?,
        0x3703 => s(ext?),
        0x3705 => i(if a.is_message { 5 } else { 1 }),
        0x0E20 => i(a.data.len().min(i32::MAX as usize) as i32),
        0x370E => s(a.content_type.clone()),
        0x3712 => s(a.content_id.clone()?),
        0x3713 => s(a.content_location.clone()?),
        // A contact photo is hidden without being inline.
        0x7FFE => extra.get(&0x7FFE).cloned().unwrap_or_else(|| b(a.inline)),
        0x370B => extra.get(&0x370B).cloned().unwrap_or(i(-1)),
        0x3714 => i(if a.inline { 4 } else { 0 }),
        0x7FFD => i(if a.inline { 8 } else { 0 }),
        0x3701 => {
            if a.is_message {
                return None;
            }
            PropValue::Binary(a.data.clone())
        }
        0x0FF6 => PropValue::Binary(num.to_le_bytes().to_vec()),
        0x0FFF => return None,
        id => extra.get(&id)?.clone(),
    };
    pv::coerce(&v, tag, cpid)
}

/// The decoded subject of an attached message (RFC 2047 words included).
fn attached_message_subject(raw: &[u8]) -> Option<String> {
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n").map_or_else(|| raw.windows(2).position(|w| w == b"\n\n").map_or(raw.len(), |p| p + 2), |p| p + 4);
    mail_parser::MessageParser::default().parse_headers(&raw[..end]).and_then(|m| m.subject().map(str::to_owned))
}

/// The properties of an exception attachment (GetPropertiesAll).
pub fn exception_attach_tags(extra: &PropMap) -> Vec<PropTag> {
    let mut v = vec![t::ATTACH_NUMBER, t::ATTACH_METHOD];
    v.extend(extra.iter().map(|(id, val)| PropTag::new(*id, val.ptype())));
    let mut seen = std::collections::HashSet::new();
    v.retain(|t| seen.insert(t.id()));
    v
}

/// The attachment columns a table reports by default.
pub fn attach_all_tags() -> Vec<PropTag> {
    vec![t::ATTACH_NUMBER, t::OBJECT_TYPE, t::ATTACH_LONG_FILENAME, t::ATTACH_FILENAME, t::DISPLAY_NAME, t::ATTACH_EXTENSION, t::ATTACH_METHOD, t::ATTACH_SIZE, t::ATTACH_MIME_TAG, t::RENDERING_POSITION, t::ATTACH_FLAGS]
}

fn junk_move_stamp(entry_id: &[u8]) -> u32 {
    compute_crc(0, entry_id)
}

pub(crate) fn compute_crc(org: u32, bytes: &[u8]) -> u32 {
    let mut crc = org;
    for &b in bytes {
        let mut c = (crc ^ u32::from(b)) & 0xFF;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
        crc = c ^ (crc >> 8);
    }
    !crc
}

#[cfg(test)]
mod stamp_tests {
    #[test]
    fn junk_move_stamp_matches_the_lab() {
        // Lab: the junk email folder entry id and the stamp stored next to it in PidTagAdditionalRenEntryIds.
        let e = hex_literal();
        assert_eq!(super::junk_move_stamp(&e), 0x9d6c_dbce);
    }

    fn hex_literal() -> Vec<u8> {
        let s = "00000000f6272848d6870a4b81d9700f3342ec380100607ba7639bc34d49a76edb5ed870c1350000000001220000";
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }
}

#[cfg(test)]
mod strip_html_tests {
    use super::strip_html;

    #[test]
    fn word_html_gives_only_the_body_text() {
        // Shaped like Outlook's compose HTML: Word settings in a conditional comment inside the head.
        let h = "<html><head><meta charset=\"utf-8\"><!--[if gte mso 9]><xml><w:WordDocument><w:TrackMoves>false</w:TrackMoves>\
                 <w:LidThemeOther>EN-US</w:LidThemeOther></w:WordDocument></xml><![endif]--><style><!-- p {margin:0} --></style>\
                 <title>t</title></head><body><!-- note --><p>Draft body text.</p></body></html>";
        assert_eq!(strip_html(h).trim(), "Draft body text.");
        // <header> is not the head.
        assert_eq!(strip_html("<header>Top</header>").trim(), "Top");
    }
}
