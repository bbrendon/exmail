//! A stored message as an Outlook `.msg` file (OWA/Outlook on the web: Download > Download as MSG).
//!
//! The properties, recipients, attachments and attached messages are the ones a MAPI client gets when it copies the message
//! (the FastTransfer writer of `ics_sync`, run in capture mode), so the file holds what Outlook sees. The container is written
//! by `ex-msg`, a port of Exchange's `MsgStorageWriter`.

use crate::env::Env;
use crate::fx::{Captured, FxWriter, mk};
use crate::ics_sync::write_message_content;
use crate::props::{PropValue, pt};
use crate::pv;
use crate::view::ItemView;
use ex_msg::msg::{Attachment, Message, Name, Prop, Value};
use crate::props::PropTag;
use ex_store::NamedPropKey;

fn fixed(bytes: &[u8]) -> Value {
    let mut b = [0u8; 8];
    b[..bytes.len()].copy_from_slice(bytes);
    Value::Fixed(b)
}

fn mv<T, const N: usize>(l: &[T], f: impl Fn(&T) -> [u8; N]) -> Value {
    Value::MvFixed(l.iter().flat_map(f).collect())
}

/// The `.msg` form of a property value: its type and how it is stored; `None` for the types a `.msg` cannot hold.
fn convert(v: &PropValue, cpid: u32) -> Option<(u16, Value)> {
    Some(match v {
        PropValue::I16(x) => (pt::I2, fixed(&x.to_le_bytes())),
        PropValue::I32(x) => (pt::LONG, fixed(&x.to_le_bytes())),
        PropValue::F32(x) => (pt::R4, fixed(&x.to_le_bytes())),
        PropValue::F64(x) => (pt::DOUBLE, fixed(&x.to_le_bytes())),
        PropValue::Currency(x) => (pt::CURRENCY, fixed(&x.to_le_bytes())),
        PropValue::AppTime(x) => (pt::APPTIME, fixed(&x.to_le_bytes())),
        PropValue::Error(x) => (pt::ERROR, fixed(&x.to_le_bytes())),
        PropValue::Bool(x) => (pt::BOOLEAN, fixed(&u16::from(*x).to_le_bytes())),
        PropValue::I64(x) => (pt::I8, fixed(&x.to_le_bytes())),
        PropValue::SysTime(x) => (pt::SYSTIME, fixed(&x.to_le_bytes())),
        PropValue::Guid(g) => (pt::CLSID, Value::Bin(g.to_bytes_le().to_vec())),
        PropValue::Unicode(s) => (pt::UNICODE, Value::Str(s.clone())),
        PropValue::Str8(b) => (pt::UNICODE, Value::Str(crate::props::decode_string8(b, cpid))),
        PropValue::Binary(b) => (pt::BINARY, Value::Bin(b.clone())),
        PropValue::MvI16(l) => (pt::MV | pt::I2, mv(l, |x| x.to_le_bytes())),
        PropValue::MvI32(l) => (pt::MV | pt::LONG, mv(l, |x| x.to_le_bytes())),
        PropValue::MvF32(l) => (pt::MV | pt::R4, mv(l, |x| x.to_le_bytes())),
        PropValue::MvF64(l) => (pt::MV | pt::DOUBLE, mv(l, |x| x.to_le_bytes())),
        PropValue::MvCurrency(l) => (pt::MV | pt::CURRENCY, mv(l, |x| x.to_le_bytes())),
        PropValue::MvAppTime(l) => (pt::MV | pt::APPTIME, mv(l, |x| x.to_le_bytes())),
        PropValue::MvI64(l) => (pt::MV | pt::I8, mv(l, |x| x.to_le_bytes())),
        PropValue::MvSysTime(l) => (pt::MV | pt::SYSTIME, mv(l, |x| x.to_le_bytes())),
        PropValue::MvGuid(l) => (pt::MV | pt::CLSID, mv(l, |x| x.to_bytes_le())),
        PropValue::MvUnicode(l) => (pt::MV | pt::UNICODE, Value::MvStr(l.clone())),
        PropValue::MvStr8(l) => (pt::MV | pt::UNICODE, Value::MvStr(l.iter().map(|b| crate::props::decode_string8(b, cpid)).collect())),
        PropValue::MvBinary(l) => (pt::MV | pt::BINARY, Value::MvBin(l.clone())),
        PropValue::Null | PropValue::ServerId(_) | PropValue::Restriction(_) | PropValue::Actions(_) => return None,
    })
}

fn prop(tag: PropTag, v: &PropValue, name: Option<NamedPropKey>, cpid: u32) -> Option<Prop> {
    let (ptype, value) = convert(v, cpid)?;
    let name = name.map(|n| match n {
        NamedPropKey::Lid { guid, lid } => Name::Lid { guid: guid.to_bytes_le(), lid },
        NamedPropKey::Name { guid, name } => Name::Str { guid: guid.to_bytes_le(), name },
    });
    Some(Prop { id: tag.id(), ptype, name, value })
}

/// Nesting of attached messages the transfer writer stops at (`write_message_content`: depth > 4 writes no children).
const MAX_DEPTH: usize = 6;

/// Rebuilds the message tree from the recorded markers and properties.
fn parse(events: &mut std::iter::Peekable<std::vec::IntoIter<Captured>>, cpid: u32, depth: usize) -> Message {
    let mut m = Message::default();
    while let Some(ev) = events.peek() {
        match ev {
            Captured::Marker(mk::END_EMBED) => break,
            Captured::Marker(mk::START_RECIP) => {
                events.next();
                let mut r = Vec::new();
                while let Some(ev) = events.next_if(|e| !matches!(e, Captured::Marker(mk::END_TO_RECIP))) {
                    if let Captured::Prop(t, v, n) = ev {
                        r.extend(prop(t, &v, n, cpid));
                    }
                }
                events.next();
                m.recipients.push(r);
            }
            Captured::Marker(mk::NEW_ATTACH) => {
                events.next();
                let mut a = Attachment::default();
                while let Some(ev) = events.next_if(|e| !matches!(e, Captured::Marker(mk::END_ATTACH))) {
                    match ev {
                        Captured::Prop(t, v, n) => a.props.extend(prop(t, &v, n, cpid)),
                        Captured::Marker(mk::START_EMBED) => {
                            let inner = parse(events, cpid, depth + 1);
                            events.next(); // END_EMBED
                            if depth < MAX_DEPTH {
                                a.embedded = Some(Box::new(inner));
                            }
                        }
                        Captured::Marker(_) => {}
                    }
                }
                events.next();
                m.attachments.push(a);
            }
            Captured::Marker(_) => {
                events.next();
            }
            Captured::Prop(..) => {
                if let Some(Captured::Prop(t, v, n)) = events.next() {
                    // PidTagMid of an attached message (always 0) identifies a stored object, not content.
                    if t.id() != 0x674A {
                        m.props.extend(prop(t, &v, n, cpid));
                    }
                }
            }
        }
    }
    // Outlook refuses a .msg without it ("Cannot read the item").
    m.props.retain(|p| p.id != STORE_SUPPORT_MASK);
    m.props.insert(0, Prop { id: STORE_SUPPORT_MASK, ptype: pt::LONG, name: None, value: fixed(&STORE_SUPPORT_MASK_VALUE.to_le_bytes()) });
    m
}

/// PidTagStoreSupportMask and the value Exchange's MSG export gives it.
const STORE_SUPPORT_MASK: u16 = 0x340D;
const STORE_SUPPORT_MASK_VALUE: i32 = 265_849;

/// The `.msg` file of a stored message, at most `limit` bytes.
pub async fn export(env: &Env, item: ex_store::Item, limit: usize) -> Result<Vec<u8>, ex_msg::Error> {
    let overlay = env.store().item_overlay(env.account(), item.id).await.map(|b| pv::from_blobs(&b)).unwrap_or_default();
    let mut view = ItemView::new(item, overlay);
    let mut w = FxWriter::new(true, env.cpid, false);
    w.capture = Some(Vec::new());
    // The best body only: the HTML body when the message has one, else the text body (as a FastTransfer copy of a message).
    write_message_content(env, &mut w, &mut view, None, true, 0, false).await;
    let events = w.capture.take().unwrap_or_default();
    let msg = parse(&mut events.into_iter().peekable(), env.cpid, 0);
    ex_msg::msg::write(&msg, limit)
}

/// [`export`] for protocol crates that run no MAPI session (the environment of `search::folder_items`: the mailbox owner).
pub async fn export_item(state: &ex_http::AppState, account: &ex_store::Account, item: ex_store::Item, limit: usize) -> Result<Vec<u8>, String> {
    let identity = std::sync::Arc::new(crate::ids::MailboxIdentity::new(account.id, &account.primary_address, &account.display_name, &state.config.hostname));
    let named = crate::named::NamedMap::default();
    named.load(&state.store, account.id).await;
    let folders = std::sync::Arc::new(crate::env::Folders::load(&state.store, account.id).await.map_err(|e| e.to_string())?);
    let access = std::sync::Arc::new(crate::rights::Access::owner(account.id, account.display_name.clone(), identity.address_book_entry_id()));
    let env = Env { state: state.clone(), identity, named: std::sync::Arc::new(named), folders, cpid: 1252, access, public: false };
    export(&env, item, limit).await.map_err(|e| e.to_string())
}
