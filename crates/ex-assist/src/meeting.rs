//! Meeting message items: the properties Exchange keeps on `IPM.Schedule.Meeting.*` messages, kept on the
//! store item (`props["meeting"]`) next to the MIME message. MAPI, EWS and ActiveSync present meeting messages
//! from [`MeetingInfo`] (see [`info_of`]).

use chrono::{DateTime, Utc};
use ex_cal::{
    goid::GlobalObjectId,
    ical::{Calendar, ImportOptions, Imported, Method},
    imip::{self, MimeOptions},
    itip::{self, MeetingMessageClass, MeetingMessageProps, meeting_type},
};
use ex_store::{Flags, FolderRole, Item, MessageUpdate, NewMessage, Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const KEY: &str = "meeting";

/// The meeting properties of a message (MS-OXOCAL: `PidLidGlobalObjectId`, `PidLidMeetingType`, ...).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MeetingInfo {
    pub global_object_id: String,
    pub clean_global_object_id: String,
    /// `PidLidMeetingType` (see `ex_cal::itip::meeting_type`).
    pub meeting_type: u32,
    pub start_whole: Option<DateTime<Utc>>,
    pub end_whole: Option<DateTime<Utc>>,
    pub location: String,
    pub is_recurring: bool,
    pub is_all_day: bool,
    pub appointment_sequence: u32,
    pub appointment_sequence_time: Option<DateTime<Utc>>,
    pub counter_proposal: bool,
    pub proposed_start: Option<DateTime<Utc>>,
    pub proposed_end: Option<DateTime<Utc>>,
    /// Response of the sender of a reply (3 accepted, 4 declined, 2 tentative).
    pub response_status: Option<i64>,
    /// `PidTagImportance` of the message (Exchange copies the calendar item's to requests and cancellations).
    #[serde(skip_serializing_if = "ex_pim::Importance::is_normal")]
    pub importance: ex_pim::Importance,
    /// `PidLidCalendarProcessed`-style flag: the assistant has seen the message.
    pub calendar_processed: bool,
    /// The message was out of date when it arrived or has been superseded.
    pub out_of_date: bool,
    /// SMTP address of the organizer of the meeting.
    pub organizer: String,
    /// Came from outside the organization (iMIP).
    pub external: bool,
    /// The sender asks for an answer.
    pub response_requested: bool,
    /// The names of the required and of the optional attendees of a request.
    pub to_attendees: String,
    pub cc_attendees: String,
    /// `X-MICROSOFT-CDO-INTENDEDSTATUS` of the meeting.
    pub intended_busy: Option<String>,
    /// `ReceivedRepresenting`: the mailbox this message is for when it sits in somebody else's mailbox (a
    /// resource delegate's copy of a request).
    pub represents: Option<String>,
    /// Item id of the calendar item the message was applied to.
    pub calendar_item: Option<i64>,
    /// The message has a non-empty body of its own.
    pub has_body: bool,
    /// The message has attachments other than its calendar part (`MapiHasAttachment`).
    pub has_attachments: bool,
    /// `AppointmentAuxiliaryFlags.RepairUpdateMessage`: a Calendar Repair Assistant update.
    pub repair_update: bool,
}

impl MeetingInfo {
    pub fn from_props(p: &MeetingMessageProps) -> MeetingInfo {
        MeetingInfo {
            global_object_id: p.global_object_id.clone(),
            clean_global_object_id: p.clean_global_object_id.clone(),
            meeting_type: p.meeting_type,
            start_whole: p.start_whole,
            end_whole: p.end_whole,
            location: p.location.clone(),
            is_recurring: p.is_recurring,
            is_all_day: p.is_all_day,
            appointment_sequence: p.appointment_sequence,
            appointment_sequence_time: p.appointment_sequence_time,
            counter_proposal: p.counter_proposal,
            proposed_start: p.proposed_start,
            proposed_end: p.proposed_end,
            response_status: p.response_status,
            importance: p.importance,
            response_requested: true,
            ..Default::default()
        }
    }

    pub fn class(&self, fallback: MeetingMessageClass) -> MeetingMessageClass {
        fallback
    }
}

/// Whether the message has a body text of its own and attachments other than the iTIP calendar parts.
pub fn body_and_attachments(raw: &[u8]) -> (bool, bool) {
    let Some(msg) = mail_parser::MessageParser::default().parse(raw) else { return (false, false) };
    let has_body = msg.body_text(0).is_some_and(|t| !t.trim().is_empty());
    let kinds: Vec<_> = msg.attachments().map(|p| part_kind(&p)).collect();
    let hidden = hidden_calendar_parts(&kinds);
    (has_body, hidden.iter().any(|h| !h))
}

/// The files of a meeting message as its calendar item keeps them: everything but the iTIP calendar parts, pictures of
/// the HTML body included.
pub fn files_of(raw: &[u8]) -> Vec<ex_pim::PimAttachment> {
    use mail_parser::PartKind;
    let Some(msg) = mail_parser::MessageParser::default().parse(raw) else { return Vec::new() };
    let kinds: Vec<_> = msg.attachments().map(|p| part_kind(&p)).collect();
    let files = msg.attachments().zip(hidden_calendar_parts(&kinds)).filter(|(_, hidden)| !hidden).map(|(p, _)| p);
    // A picture the parser counts as part of the body is an (inline) attachment all the same.
    let pictures = msg.parts().filter(|p| !p.is_attachment() && p.is_inline() && p.content_id().is_some() && matches!(p.kind(), PartKind::InlineBinary | PartKind::Binary));
    files
        .chain(pictures)
        .map(|p| {
            let is_message = p.is_message();
            let (t, s, _) = part_kind(&p);
            let a = Attachment {
                name: p.attachment_name().unwrap_or_default().to_owned(),
                content_type: if is_message { MESSAGE_TYPE.to_owned() } else if t.is_empty() || s.is_empty() { "application/octet-stream".to_owned() } else { format!("{t}/{s}") },
                content_id: p.content_id().map(|c| c.trim_matches(['<', '>']).to_owned()),
                inline: p.is_inline() && p.content_id().is_some(),
                is_message,
                data: if is_message { p.raw_body().to_vec() } else { p.decoded().into_owned() },
            };
            a.to_pim()
        })
        .collect()
}

/// (type, subtype, has a `method` parameter) of a part, for [`hidden_calendar_parts`].
fn part_kind(p: &mail_parser::MessagePart<'_>) -> (String, String, bool) {
    let ct = p.content_type();
    (ct.map(|c| c.ctype().to_ascii_lowercase()).unwrap_or_default(), ct.and_then(|c| c.subtype()).map(str::to_ascii_lowercase).unwrap_or_default(), ct.and_then(|c| c.attribute("method")).is_some())
}

/// Which parts of a message are its iTIP calendar object, not attachments: Exchange converts the `text/calendar`
/// part of a meeting message into the message's own properties, nothing of it is left as an `invite.ics`.
/// `parts` are (type, subtype, has a `method` parameter) of the attachments in order; the result is true for the
/// parts to hide. A calendar part is only hidden when the message has an iTIP (`method`) part.
// The inbound content conversion (`ICalendar` / `MeetingMessage` from `text/calendar`) consumes the part.
pub fn hidden_calendar_parts(parts: &[(String, String, bool)]) -> Vec<bool> {
    let calendar = |t: &str, s: &str| (t == "text" && s == "calendar") || (t == "application" && s == "ics");
    let itip = parts.iter().any(|(t, s, m)| calendar(t, s) && *m);
    parts.iter().map(|(t, s, _)| itip && calendar(t, s)).collect()
}

/// The meeting properties of a stored message item.
pub fn info_of(item: &Item) -> Option<MeetingInfo> {
    item.props.get(KEY).and_then(|v| serde_json::from_value(v.clone()).ok())
}

pub fn is_meeting_class(class: &str) -> bool {
    class.to_ascii_lowercase().starts_with("ipm.schedule.meeting")
}

pub fn is_request_family(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c.starts_with("ipm.schedule.meeting.request") || c.starts_with("ipm.schedule.meeting.canceled")
}

pub fn is_response_family(class: &str) -> bool {
    class.to_ascii_lowercase().starts_with("ipm.schedule.meeting.resp")
}

/// Class and meeting properties of a message whose iTIP content `itip::process` has no opinion on (no matching
/// calendar item for a reply or cancellation): derived from the message alone.
// The meeting message classes are decided by the sender's conversion (`IPM.Schedule.Meeting.*`
// per METHOD / PARTSTAT); the properties come from the iCalendar object.
pub fn props_from_calendar(cal: &Calendar, now: DateTime<Utc>, zone: &ex_cal::Zone) -> Option<MeetingMessageProps> {
    let method = cal.method.clone()?;
    let imp: Vec<Imported> = ex_cal::ical::items_from_calendar(cal, &ImportOptions::new(zone.clone(), now));
    let imp = imp.first()?;
    let partstat = imp.item.attendees.first().map(|a| ex_cal::ical::partstat_of(a.response));
    let class = MeetingMessageClass::for_message(&method, partstat)?;
    let goid = imp.item.global_object_id.as_deref().and_then(|g| GlobalObjectId::from_base64(g).ok()).unwrap_or_else(|| GlobalObjectId::from_uid(&ex_cal::goid::uid_of_item(&imp.item)));
    let clean = goid.clean();
    let inst = match imp.recurrence_id {
        Some(t) => clean.for_instance(zone.to_local(t).date()),
        None => clean.clone(),
    };
    let c = &imp.item;
    Some(MeetingMessageProps {
        message_class: class.class_name(),
        global_object_id: inst.to_base64(),
        clean_global_object_id: clean.to_base64(),
        meeting_type: match method {
            Method::Request => if c.sequence == 0 { meeting_type::REQUEST } else { meeting_type::FULL },
            Method::Cancel => meeting_type::FULL,
            _ => meeting_type::EMPTY,
        },
        start_whole: c.start,
        end_whole: c.end,
        location: c.location.clone(),
        is_recurring: c.recurrence.is_some(),
        is_all_day: c.all_day,
        appointment_sequence: c.sequence,
        appointment_sequence_time: c.dtstamp,
        counter_proposal: method == Method::Counter,
        // The DTSTART / DTEND of a COUNTER are the proposed times.
        proposed_start: if method == Method::Counter { c.start } else { None },
        proposed_end: if method == Method::Counter { c.end } else { None },
        response_status: match partstat {
            Some("ACCEPTED") => Some(3),
            Some("DECLINED") => Some(4),
            Some("TENTATIVE") => Some(2),
            // A COUNTER without an answer is a Resp.Tent.
            _ if method == Method::Counter => Some(2),
            _ => None,
        },
        importance: if matches!(method, Method::Request | Method::Cancel) { c.importance } else { ex_pim::Importance::Normal },
    })
}

/// Sets the class and meeting properties of a delivered message.
pub async fn stamp(store: &Store, account: i64, item: &Item, class: &str, info: &MeetingInfo) -> ex_store::Result<Item> {
    let mut props = if item.props.is_object() { item.props.clone() } else { json!({}) };
    props[KEY] = serde_json::to_value(info).unwrap_or(Value::Null);
    store.update_message(account, item.id, MessageUpdate { item_class: Some(class.to_owned()), props: Some(props), ..Default::default() }).await
}

/// All meeting messages in a folder with their properties.
pub async fn messages_in(store: &Store, account: i64, folder: i64) -> ex_store::Result<Vec<(Item, MeetingInfo)>> {
    Ok(store.items(account, folder).await?.into_iter().filter(|i| is_meeting_class(&i.item_class)).filter_map(|i| info_of(&i).map(|m| (i, m))).collect())
}

/// The RFC 5322 message for an iTIP message.
pub fn compose(msg: &itip::Message, from_name: &str, now: DateTime<Utc>, hostname: &str, text: Option<String>, html: Option<String>) -> ex_cal::Result<Vec<u8>> {
    let mut o = MimeOptions::new(now);
    o.message_id = Some(format!("<{}@{hostname}>", uuid::Uuid::new_v4()));
    o.from_name = Some(from_name.to_owned()).filter(|n| !n.is_empty());
    o.text = text;
    o.html = html;
    imip::build(msg, &o).map(String::into_bytes)
}

/// A file the organizer attached to a meeting.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Attachment {
    pub name: String,
    pub content_type: String,
    pub content_id: Option<String>,
    pub inline: bool,
    /// `data` is a whole message (`message/rfc822`).
    pub is_message: bool,
    pub data: Vec<u8>,
}

/// Content type of an attached message; a calendar item has no other mark for one.
const MESSAGE_TYPE: &str = "message/rfc822";

impl Attachment {
    /// The attachment as a calendar item stores it, with a persistent id of its own.
    pub fn to_pim(&self) -> ex_pim::PimAttachment {
        ex_pim::PimAttachment {
            id: format!("a{}", &uuid::Uuid::new_v4().simple().to_string()[..16]),
            name: self.name.clone(),
            content_type: if self.is_message { MESSAGE_TYPE.to_owned() } else { self.content_type.clone() },
            content_id: self.content_id.clone(),
            inline: self.inline,
            size: self.data.len() as u64,
            data: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &self.data),
        }
    }

    pub fn from_pim(a: &ex_pim::PimAttachment) -> Attachment {
        let text: String = a.data.split_whitespace().collect();
        Attachment {
            name: a.name.clone(),
            content_type: a.content_type.clone(),
            content_id: a.content_id.clone(),
            inline: a.inline,
            is_message: a.content_type.eq_ignore_ascii_case(MESSAGE_TYPE),
            data: base64::Engine::decode(&base64::engine::general_purpose::STANDARD, text).unwrap_or_default(),
        }
    }
}

/// Wraps a composed meeting message and its attachments into `multipart/mixed`.
// The attachments travel on the meeting request itself, next to the calendar part.
pub fn with_attachments(raw: Vec<u8>, attachments: &[Attachment]) -> Vec<u8> {
    use base64::Engine;
    if attachments.is_empty() {
        return raw;
    }
    let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else { return raw };
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let Some((top, ctype)) = head.rsplit_once("\r\nContent-Type: ") else { return raw };
    // No quote, control or line break of a client's value reaches a header.
    let safe = |s: &str| s.chars().filter(|c| !c.is_control() && *c != '"' && *c != '\\').collect::<String>();
    let boundary = format!("mix_{}", uuid::Uuid::new_v4().simple());
    let mut out = format!("{top}\r\nContent-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\nContent-Type: {ctype}\r\n\r\n").into_bytes();
    out.extend_from_slice(&raw[end + 4..]);
    for a in attachments {
        let valid = |s: &str| s.split_once('/').is_some_and(|(t, u)| [t, u].iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"-+._".contains(&b))));
        let kind = if a.is_message { "message/rfc822" } else if valid(&a.content_type) { a.content_type.as_str() } else { "application/octet-stream" };
        let name = safe(&a.name);
        let name = if name.is_ascii() { format!("filename=\"{name}\"") } else { format!("filename*=utf-8''{}", name.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect::<String>()) };
        out.extend_from_slice(format!("\r\n--{boundary}\r\nContent-Type: {kind}\r\nContent-Disposition: {}; {name}\r\n", if a.inline { "inline" } else { "attachment" }).as_bytes());
        if let Some(cid) = a.content_id.as_deref().map(safe).filter(|c| !c.is_empty()) {
            out.extend_from_slice(format!("Content-ID: <{}>\r\n", cid.trim_matches(['<', '>'])).as_bytes());
        }
        if a.is_message {
            out.extend_from_slice(b"\r\n");
            out.extend_from_slice(&a.data);
        } else {
            out.extend_from_slice(b"Content-Transfer-Encoding: base64\r\n\r\n");
            for line in base64::engine::general_purpose::STANDARD.encode(&a.data).as_bytes().chunks(76) {
                out.extend_from_slice(line);
                out.extend_from_slice(b"\r\n");
            }
        }
    }
    out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    out
}

/// Puts the stored conversation index (`item.conv_index`) of the calendar item a meeting message is about in its
/// `Thread-Index` header, so the message carries the item's index instead of a new one.
// A meeting request / response / cancellation copies PidTagConversationIndex from the calendar item
// (`CalendarItemProperties`, lab: Thread-Index `Ad2K...`, the form the store stamps on a calendar item).
pub async fn with_item_index(store: &Store, account: i64, msg: &itip::Message, raw: Vec<u8>) -> Vec<u8> {
    let Some(uid) = msg.calendar.events.first().map(|e| e.uid.clone()).filter(|u| !u.is_empty()) else { return raw };
    let Ok((_, entries)) = crate::calendar::entries(store, account).await else { return raw };
    let index = entries.iter().find(|e| ex_cal::goid::uid_of_item(&e.cal) == uid).and_then(|e| e.item.conv_index.clone());
    with_thread_index(raw, index.as_deref())
}

/// `with_item_index` for an answer: the index of the item with one child block (a reply in the conversation).
pub async fn with_item_child_index(store: &Store, account: i64, msg: &itip::Message, raw: Vec<u8>, now: DateTime<Utc>) -> Vec<u8> {
    let Some(uid) = msg.calendar.events.first().map(|e| e.uid.clone()).filter(|u| !u.is_empty()) else { return raw };
    let Ok((_, entries)) = crate::calendar::entries(store, account).await else { return raw };
    let index = entries.iter().find(|e| ex_cal::goid::uid_of_item(&e.cal) == uid).and_then(|e| e.item.conv_index.clone());
    with_child_index(raw, index.as_deref(), now)
}

/// `Thread-Index` of an answer to a message with the conversation index `parent`: the parent's bytes and one child block.
// A response is created from the request, whose index is `ConversationIndex.CreateFromParent(request index)`.
pub fn with_child_index(raw: Vec<u8>, parent: Option<&[u8]>, now: DateTime<Utc>) -> Vec<u8> {
    match parent.filter(|p| ex_store::conversation::is_valid(p)) {
        Some(p) => with_thread_index(raw, Some(&create_from_parent(p, now))),
        None => raw,
    }
}

/// `ConversationIndex.CreateFromParent(parentBytes, messageTime)`: the child block is the time since the last block of the
/// parent in a compressed form, and the low byte of the message's ticks.
pub fn create_from_parent(parent: &[u8], time: DateTime<Utc>) -> Vec<u8> {
    let filetime = ((time.timestamp() + 11_644_473_600) as u64) * 10_000_000 + u64::from(time.timestamp_subsec_nanos() / 100);
    let mut out = parent.to_vec();
    let msg_time = filetime & !0xFFFF;
    let mut last: u64 = 0;
    for &b in &parent[1..6] {
        last |= u64::from(b);
        last <<= 8;
    }
    last <<= 8;
    let mut j = 22;
    while j + 5 <= parent.len() {
        let (b0, b1, b2, b3) = (u32::from(parent[j]), u32::from(parent[j + 1]), u32::from(parent[j + 2]), u32::from(parent[j + 3]));
        let delta = if b0 & 0x80 != 0 {
            let hi = u64::from(((b0 & 0x7F) << 15) | (b1 << 7) | (b2 >> 1));
            (hi << 32) | u64::from((b2 << 31) | (b3 << 23))
        } else {
            let hi = u64::from(((b0 & 0x7F) << 10) | (b1 << 2) | (b2 >> 6));
            (hi << 32) | u64::from((b2 << 26) | (b3 << 18))
        };
        last = last.wrapping_add(delta);
        j += 5;
    }
    let diff = last.abs_diff(msg_time);
    let (first, rest): (u8, u32);
    if (diff >> 32) & 0xFE0000 == 0 {
        let mut v = ((diff >> 32) & 0x1FFFF) as u32;
        v <<= 14;
        v |= ((diff & 0xFFFC_0000) >> 18) as u32;
        first = ((v & 0xFF00_0000) >> 24) as u8;
        rest = v;
    } else {
        let mut v = ((diff >> 32) & 0x3F_FFFF) as u32;
        v <<= 9;
        v |= ((diff & 0xFF80_0000) >> 23) as u32;
        first = (((v & 0x7F00_0000) >> 24) as u8) | 0x80;
        rest = v;
    }
    out.push(first);
    out.push(((rest & 0xFF_0000) >> 16) as u8);
    out.push(((rest & 0xFF00) >> 8) as u8);
    out.push((rest & 0xFF) as u8);
    // `messageTime.UtcTicks & 0xFF`: ticks are 100 ns since 0001-01-01.
    let ticks = filetime + 504_911_232_000_000_000;
    out.push((ticks & 0xFF) as u8);
    out
}

/// Prepends `Thread-Index` with the base64 of a conversation index (nothing when `None` or not a valid index).
pub fn with_thread_index(raw: Vec<u8>, index: Option<&[u8]>) -> Vec<u8> {
    use base64::Engine;
    let Some(index) = index.filter(|i| ex_store::conversation::is_valid(i)) else { return raw };
    let mut out = format!("Thread-Index: {}\r\n", base64::engine::general_purpose::STANDARD.encode(index)).into_bytes();
    out.extend_from_slice(&raw);
    out
}

/// Sets the `Importance` header of a composed message (0 low, 1 normal, 2 high); `None` leaves it out.
// The response takes `EventParameters.Importance` as the message importance.
pub fn with_importance(raw: Vec<u8>, importance: Option<u8>) -> Vec<u8> {
    let name = match importance {
        Some(0) => "low",
        Some(1) => "normal",
        Some(2) => "high",
        _ => return raw,
    };
    let mut out = format!("Importance: {name}\r\n").into_bytes();
    out.extend_from_slice(&raw);
    out
}

/// A meeting message sent without a copy in Sent Items: a hold keeps it in Recoverable Items\\Purges, with its class
/// as the copy would have it. It has been sent, so a failure here is only logged.
pub async fn keep_unsaved(store: &Store, account: i64, raw: &[u8], msg: &itip::Message) {
    if let Err(e) = store.keep_typed_without_copy(account, sent_message(raw, msg)).await {
        tracing::error!("keeping a sent meeting message of a held mailbox: {e}");
    }
}

fn sent_message(raw: &[u8], msg: &itip::Message) -> NewMessage {
    let mut info = MeetingInfo::from_props(&msg.props);
    info.calendar_processed = true;
    info.organizer = msg.from.clone();
    NewMessage {
        item_class: msg.class.class_name().to_owned(),
        flags: Flags::SEEN,
        raw: Some(raw.to_vec()),
        props: json!({ KEY: info }),
        ..Default::default()
    }
}

/// Keeps a copy of a sent meeting message in Sent Items, as a meeting message item.
pub async fn save_sent_copy(store: &Store, account: i64, raw: &[u8], msg: &itip::Message) -> ex_store::Result<Item> {
    let folder = store.folder_by_role(account, FolderRole::SentItems).await?;
    store.create_message(account, folder.id, sent_message(raw, msg)).await
}
