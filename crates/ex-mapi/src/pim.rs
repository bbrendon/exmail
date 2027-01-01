//! Mapping between MAPI properties and the `ex-pim` model, so appointments, contacts, tasks and notes
//! created or edited through MAPI are the same items EWS and ActiveSync see (and the other way around).
//!
//! Only standard properties are mapped (named ones through [`crate::named_defs`]). Properties without a
//! counterpart in the model stay in the item overlay.

use crate::named::{NamedDef, NamedMap};
use crate::named_defs as nd;
use crate::props::PropValue;
use crate::pv::{self, PropMap};
use chrono::{DateTime, Utc};
use ex_pim::{Body, BodyKind, BusyStatus, CalendarItem, Contact, Importance, Note, PostalAddress, ResponseStatus, Sensitivity, Task};
use serde_json::Value;

pub use ex_pim::{CLASS_APPOINTMENT, CLASS_CONTACT, CLASS_NOTE, CLASS_TASK};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Appointment,
    Contact,
    Task,
    Note,
}

/// The PIM kind of a message class (`IPM.Appointment`, `IPM.Appointment.Foo`, `IPM.Schedule.Meeting.Request`, ...).
pub fn kind_of(class: &str) -> Option<Kind> {
    let c = class.to_ascii_lowercase();
    let is = |p: &str| c == p || c.starts_with(&format!("{p}."));
    if is("ipm.appointment") {
        Some(Kind::Appointment)
    } else if is("ipm.contact") {
        Some(Kind::Contact)
    } else if is("ipm.task") {
        Some(Kind::Task)
    } else if is("ipm.stickynote") {
        Some(Kind::Note)
    } else {
        None
    }
}

/// Is the class one this crate stores as a PIM item (no MIME)?
pub fn is_pim_class(class: &str) -> bool {
    kind_of(class).is_some()
}

/// Is the class a private distribution list (`IPM.DistList`)? Its projection is read only for items without MIME.
pub fn is_dist_list(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c == "ipm.distlist" || c.starts_with("ipm.distlist.")
}

/// Does the class have a projection of its own (a PIM item, a distribution list or a meeting message)?
fn has_projection(class: &str) -> bool {
    kind_of(class).is_some() || is_dist_list(class) || ex_assist::meeting::is_meeting_class(class)
}

/// The names of the well-known properties a projection needs.
fn needed_keys(class: &str, subject: &str, props: &Value) -> Vec<ex_store::NamedPropKey> {
    let all = NamedMap::every_definition();
    to_props(class, subject, props, all).keys().filter_map(|id| all.key_of(*id)).collect()
}

/// Registers the names the projection of this item needs (Exchange registers a name when it is first used, by whoever
/// writes the property: an appointment, task or contact created through EWS has its names already, while a mailbox
/// exmail fills from a store write has none until something registers them).
pub async fn ensure_names(env: &crate::env::Env, class: &str, subject: &str, props: &Value) {
    if !has_projection(class) {
        return;
    }
    let keys = needed_keys(class, subject, props);
    if keys.is_empty() || (env.named.is_loaded() && keys.iter().all(|k| env.named.id_of_key(k).is_some())) {
        return;
    }
    env.named.ids_for(env.store(), env.account(), &keys, true).await;
}

/// A sample item of each kind with every field set: what the items of a folder may carry.
fn samples() -> Vec<(ex_store::FolderRole, &'static str, &'static str, Value)> {
    use ex_store::FolderRole as R;
    let now = Utc::now();
    let cal = CalendarItem { uid: "sample".into(), start: Some(now), end: Some(now), location: "x".into(), reminder_minutes: Some(15), ..Default::default() };
    let mut contact = Contact { file_as: "x".into(), display_name: "x".into(), picture: Some("eA==".into()), ..Default::default() };
    contact.extra.insert("FileAsMapping".into(), serde_json::json!("LastCommaFirst"));
    for k in ["EmailAddress1", "EmailAddress2", "EmailAddress3"] {
        contact.emails.insert(k.into(), "x@x".into());
    }
    contact.im.insert("ImAddress1".into(), "x".into());
    let task = Task { subject: "x".into(), start: Some(now), due: Some(now), complete: true, completed_at: Some(now), reminder: Some(now), actual_work: Some(1), total_work: Some(1), change_count: 1, recurrence: Some(ex_pim::Recurrence { pattern: ex_pim::RecurrencePattern::Daily, interval: 1, range: Default::default(), first_day_of_week: None }), ..Default::default() };
    let goid = ex_cal::goid::GlobalObjectId::from_uid("sample");
    let meeting = ex_assist::meeting::MeetingInfo {
        global_object_id: goid.to_base64(),
        clean_global_object_id: goid.clean().to_base64(),
        meeting_type: 1,
        start_whole: Some(now),
        end_whole: Some(now),
        location: "x".into(),
        appointment_sequence_time: Some(now),
        counter_proposal: true,
        proposed_start: Some(now),
        proposed_end: Some(now),
        response_status: Some(3),
        ..Default::default()
    };
    vec![
        (R::Calendar, "appointment", CLASS_APPOINTMENT, cal.to_props()),
        (R::Contacts, "contact", CLASS_CONTACT, contact.to_props()),
        // Enough members to go to the stream (`DistributionListMaxMembersPropertySize`).
        (R::Contacts, "distlist", "IPM.DistList", serde_json::json!({"display_name": "x", "members": (0..200).map(|i| serde_json::json!({"name": format!("Member {i}"), "email": format!("member{i}@x.test")})).collect::<Vec<_>>()})),
        (R::Inbox, "meeting", "IPM.Schedule.Meeting.Request", serde_json::json!({ ex_assist::meeting::KEY: meeting })),
        (R::Tasks, "task", CLASS_TASK, task.to_props()),
    ]
}

/// A client asking for names without the create flag (`RopGetPropertyIdsFromNames`) before it reads an item created
/// outside MAPI: the names the items of a folder carry are registered when the folder has any item. Only the kinds
/// whose names the client asked for are looked at.
pub async fn ensure_folder_names(env: &crate::env::Env, wanted: &[ex_store::NamedPropKey]) {
    for (role, label, class, props) in samples() {
        if env.named.pim_ready(label) {
            continue;
        }
        let keys = needed_keys(class, "x", &props);
        if !keys.iter().any(|k| wanted.contains(k)) {
            continue;
        }
        let Ok(folder) = env.store().folder_by_role(env.account(), role).await else { continue };
        // A meeting message sits in the Inbox among everything else: look at the newest items.
        let present = if label == "meeting" {
            env.store().items_newest(env.account(), folder.id, 200).await.is_ok_and(|items| items.iter().any(|i| ex_assist::meeting::is_meeting_class(&i.item_class)))
        } else {
            env.store().folder_counts(env.account(), folder.id).await.is_ok_and(|c| c.total > 0)
        };
        if !present {
            continue;
        }
        if env.named.ids_for(env.store(), env.account(), &keys, true).await.iter().all(Option::is_some) {
            env.named.set_pim_ready(label);
        }
    }
}

fn named_id(named: &NamedMap, d: &NamedDef) -> Option<u16> {
    named.id_of(d)
}

fn time(dt: DateTime<Utc>) -> PropValue {
    PropValue::SysTime(pv::filetime(dt))
}

fn text(s: &str) -> Option<PropValue> {
    (!s.is_empty()).then(|| PropValue::Unicode(s.to_owned()))
}

/// Standard text properties of contacts: (property id, getter, setter).
const CONTACT_TEXT: &[(u16, &str)] = &[
    (0x3001, "display_name"),
    (0x3A06, "given_name"),
    (0x3A11, "surname"),
    (0x3A44, "middle_name"),
    (0x3A45, "prefix"),
    (0x3A05, "suffix"),
    (0x3A4F, "nickname"),
    (0x3A0A, "initials"),
    (0x3A16, "company_name"),
    (0x3A18, "department"),
    (0x3A17, "job_title"),
    (0x3A19, "office_location"),
    (0x3A46, "profession"),
    (0x3A4E, "manager"),
    (0x3A30, "assistant_name"),
    (0x3A48, "spouse_name"),
    (0x3A51, "web_page"),
];

/// Phone number properties: (property id, key in `Contact::phones`).
const CONTACT_PHONES: &[(u16, &str)] = &[
    (0x3A08, "BusinessPhone"),
    (0x3A1B, "BusinessPhone2"),
    (0x3A24, "BusinessFax"),
    (0x3A09, "HomePhone"),
    (0x3A2F, "HomePhone2"),
    (0x3A25, "HomeFax"),
    (0x3A1C, "MobilePhone"),
    (0x3A1E, "CarPhone"),
    (0x3A21, "Pager"),
    (0x3A1D, "RadioPhone"),
    (0x3A2E, "AssistantPhone"),
    (0x3A57, "CompanyMainPhone"),
    (0x3A1F, "OtherTelephone"),
];

/// Postal address properties: (kind key, street, city, state, postal code, country).
const CONTACT_ADDRESSES: &[(&str, [u16; 5])] = &[
    ("Home", [0x3A5D, 0x3A59, 0x3A5C, 0x3A5B, 0x3A5A]),
    ("Business", [0x3A29, 0x3A27, 0x3A28, 0x3A2A, 0x3A26]),
    ("Other", [0x3A63, 0x3A5F, 0x3A62, 0x3A61, 0x3A60]),
];

/// The address type and display name of the e-mail slots: (key in `Contact::emails`, type, display name).
fn email_slot_defs() -> [(&'static str, &'static NamedDef, &'static NamedDef); 3] {
    [
        ("EmailAddress1", &nd::LID_EMAIL1_ADDRESS_TYPE, &nd::LID_EMAIL1_DISPLAY_NAME),
        ("EmailAddress2", &nd::LID_EMAIL2_ADDRESS_TYPE, &nd::LID_EMAIL2_DISPLAY_NAME),
        ("EmailAddress3", &nd::LID_EMAIL3_ADDRESS_TYPE, &nd::LID_EMAIL3_DISPLAY_NAME),
    ]
}

const TASK_STATUS_NAMES: [&str; 5] = ["NotStarted", "InProgress", "Completed", "WaitingOnOthers", "Deferred"];

/// The original entry id properties of the e-mail slots.
fn email_original_entry_id_defs() -> [&'static NamedDef; 3] {
    [&nd::LID_EMAIL1_ORIGINAL_ENTRY_ID, &nd::LID_EMAIL2_ORIGINAL_ENTRY_ID, &nd::LID_EMAIL3_ORIGINAL_ENTRY_ID]
}

fn file_as_id(name: &str) -> Option<i32> {
    Some(match name {
        "None" => -1,
        "Empty" => 0,
        "LastName" => 14865,
        "LastCommaFirst" => 32791,
        "FirstSpaceLast" => 32823,
        "Company" => 14870,
        "LastCommaFirstCompany" => 32793,
        "CompanyLastCommaFirst" => 32792,
        "LastFirst" => 32816,
        "LastFirstCompany" => 32820,
        "CompanyLastFirst" => 32818,
        "LastFirstSuffix" => 32822,
        "LastSpaceFirstCompany" => 32821,
        "CompanyLastSpaceFirst" => 32819,
        "LastSpaceFirst" => 32817,
        "DisplayName" => 12289,
        "FirstName" | "GivenName" => 14854,
        "LastFirstMiddleSuffix" => 32824,
        _ => return None,
    })
}

/// The photo of a contact (decoded) and its content type.
fn contact_photo(c: &Contact) -> Option<(Vec<u8>, &'static str)> {
    use base64::Engine as _;
    let data = base64::engine::general_purpose::STANDARD.decode(c.picture.as_deref()?.split_whitespace().collect::<String>()).ok().filter(|d| !d.is_empty())?;
    let ty = if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if data.starts_with(b"GIF8") {
        "image/gif"
    } else if data.starts_with(b"BM") {
        "image/bmp"
    } else {
        "image/jpeg"
    };
    Some((data, ty))
}

/// The attached files the model of an appointment, contact or task keeps.
fn model_files(class: &str, props: &Value) -> Vec<ex_pim::PimAttachment> {
    match kind_of(class) {
        Some(Kind::Appointment) => CalendarItem::from_props(props).attachments,
        Some(Kind::Contact) => Contact::from_props(props).attachments,
        Some(Kind::Task) => Task::from_props(props).attachments,
        _ => Vec::new(),
    }
}

/// The files of an appointment, contact or task, numbered from `first`.
pub fn file_attachments(class: &str, props: &Value, first: u32) -> Vec<(u32, crate::mimeview::Att, PropMap)> {
    if !has_files(class, props, |_| true) {
        return Vec::new();
    }
    model_files(class, props)
        .iter()
        .map(ex_assist::meeting::Attachment::from_pim)
        .zip(first..)
        .map(|(a, n)| (n, crate::mimeview::Att { name: a.name, content_type: a.content_type, content_id: a.content_id, content_location: None, inline: a.inline, is_message: a.is_message, data: a.data }, PropMap::new()))
        .collect()
}

pub fn is_appointment(class: &str) -> bool {
    kind_of(class) == Some(Kind::Appointment)
}

/// Numbers of the files [`unseen_files`] keeps: out of the way of the numbers a client gives its attachments.
const UNSEEN: u32 = 0x8000_0000;

/// The files of an item Outlook was never shown: those stored before MAPI listed them (copied from the old server)
/// have no id. An upload replaces the attachments with those Outlook has, so its list says nothing about these.
pub fn unseen_files(class: &str, props: &Value) -> Vec<(u32, crate::mimeview::Att, PropMap)> {
    let files = file_attachments(class, props, UNSEEN);
    files.into_iter().zip(model_files(class, props)).filter(|(_, f)| f.id.is_empty()).map(|(a, _)| a).collect()
}

/// Stores the attachments a client saved with an appointment, contact or task. A contact's photo is the attachment the
/// client flagged `PidTagAttachmentContactPhoto`. The attachments that stand for modified occurrences are part
/// of the recurrence, not files. A file that was there before keeps its id.
// The attachments of a calendar item are those the client saved; `IsCalendarException` is
// `AttachmentPropertyBag.IsCalendarExceptionFlag` (AttachCalendarFlags & 6).
// The flags alone tell: Outlook writes the exception start and end time on every attachment.
// Every attachment is stored, whatever the item's class; the photo is the one with `IsContactPhoto`
// (`Contact.GetPhotoStream`).
pub fn set_file_attachments(class: &str, props: &mut Value, atts: &[(u32, crate::mimeview::Att, PropMap)]) {
    let contact = kind_of(class) == Some(Kind::Contact);
    let photo = |extra: &PropMap| contact && matches!(extra.get(&0x7FFF), Some(PropValue::Bool(true)));
    let exception = |a: &crate::mimeview::Att, extra: &PropMap| is_exception_attachment(a) || extra.get(&0x7FFD).and_then(int_of).is_some_and(|f| f & 6 != 0);
    let mut old = model_files(class, props);
    let mut files = Vec::new();
    let (kept, sent): (Vec<_>, Vec<_>) = atts.iter().filter(|(_, a, extra)| !photo(extra) && !exception(a, extra) && !(a.is_message && a.data.is_empty())).partition(|(n, _, _)| *n >= UNSEEN);
    // What the client sent comes first: a kept file it turns out to have is not stored twice.
    for (n, a, _) in sent.into_iter().chain(kept) {
        let new = ex_assist::meeting::Attachment { name: a.name.clone(), content_type: a.content_type.clone(), content_id: a.content_id.clone(), inline: a.inline, is_message: a.is_message, data: a.data.clone() };
        let same = old.iter().position(|o| o.name == a.name && ex_assist::meeting::Attachment::from_pim(o).data == a.data).map(|i| old.remove(i));
        match same {
            Some(o) if *n >= UNSEEN => files.push(o),
            None if *n >= UNSEEN => {}
            Some(o) => {
                let new = new.to_pim();
                let id = if o.id.is_empty() { new.id } else { o.id };
                files.push(ex_pim::PimAttachment { id, content_id: new.content_id, inline: new.inline, ..o });
            }
            None => files.push(new.to_pim()),
        }
    }
    match kind_of(class) {
        Some(Kind::Appointment) => {
            let mut c = CalendarItem::from_props(props);
            c.attachments = files;
            *props = c.to_props();
        }
        Some(Kind::Contact) => {
            use base64::Engine as _;
            let mut c = Contact::from_props(props);
            c.attachments = files;
            let picture = atts.iter().find(|(_, a, extra)| photo(extra) && !a.data.is_empty()).map(|(_, a, _)| &a.data);
            // The same picture keeps its stored text.
            if contact_photo(&c).map(|(d, _)| d).as_ref() != picture {
                c.picture = picture.map(|d| base64::engine::general_purpose::STANDARD.encode(d));
            }
            *props = c.to_props();
        }
        Some(Kind::Task) => {
            let mut t = Task::from_props(props);
            t.attachments = files;
            *props = t.to_props();
        }
        _ => {}
    }
}

/// Whether the item has a file a client lists as an attachment (a picture of the body is none).
pub fn has_file_attachments(class: &str, props: &Value) -> bool {
    has_files(class, props, |a| a.get("inline").and_then(Value::as_bool) != Some(true))
}

// Looks at the stored value itself: a table asks this for every row, and the files can be large.
fn has_files(class: &str, props: &Value, wanted: impl Fn(&Value) -> bool) -> bool {
    matches!(kind_of(class), Some(Kind::Appointment | Kind::Contact | Kind::Task)) && props.get("attachments").and_then(Value::as_array).is_some_and(|l| l.iter().any(wanted))
}

/// The photo attachment of a contact: a file attachment named `ContactPicture.jpg` flagged
/// `PidTagAttachmentContactPhoto`.
pub fn contact_photo_attachments(class: &str, props: &Value) -> Vec<(u32, crate::mimeview::Att, PropMap)> {
    if kind_of(class) != Some(Kind::Contact) {
        return Vec::new();
    }
    let Some((data, content_type)) = contact_photo(&Contact::from_props(props)) else { return Vec::new() };
    let mut extra = PropMap::new();
    // PidTagAttachmentHidden: Outlook writes it beside the photo flag, and the store keeps it (lab).
    extra.insert(0x7FFE, PropValue::Bool(true));
    extra.insert(0x7FFF, PropValue::Bool(true));
    vec![(0, crate::mimeview::Att { name: "ContactPicture.jpg".into(), content_type: content_type.into(), data, ..Default::default() }, extra)]
}

fn email_defs() -> [(&'static NamedDef, &'static str); 3] {
    [(&nd::LID_EMAIL1_EMAIL_ADDRESS, "EmailAddress1"), (&nd::LID_EMAIL2_EMAIL_ADDRESS, "EmailAddress2"), (&nd::LID_EMAIL3_EMAIL_ADDRESS, "EmailAddress3")]
}

/// The `PidLidTaskRecurrence` blob: the primary part of the recurrence pattern with the start date of the task.
fn task_recurrence_blob(t: &Task) -> Option<Vec<u8>> {
    let start = t.start.or(t.due)?;
    let c = CalendarItem { start: Some(start), end: Some(start), recurrence: t.recurrence.clone(), ..Default::default() };
    let zone = ex_cal::Zone::for_item(&c);
    Some(ex_cal::mapi_recur::Blob::from_item(&c, &zone).ok()?.primary_bytes(t.regenerate))
}

/// Properties of PIM items a client may write itself: a value in the overlay (not consumed by [`apply`]) is the client's
/// and wins over the one the projection derives, which is only the default Exchange writes.
pub fn client_may_own(def: &NamedDef) -> bool {
    [&nd::LID_TASK_F_RECURRING, &nd::LID_IS_RECURRING, &nd::LID_TASK_RECURRENCE, &nd::LID_TASK_DEAD_OCCURRENCE, &nd::LID_HAS_PICTURE, &nd::LID_FILE_UNDER_ID, &nd::LID_EMAIL1_ORIGINAL_ENTRY_ID, &nd::LID_EMAIL2_ORIGINAL_ENTRY_ID, &nd::LID_EMAIL3_ORIGINAL_ENTRY_ID, &nd::LID_F_INVITED, &nd::LID_INTENDED_BUSY_STATUS]
        .iter()
        .any(|d| d.key() == def.key())
}

/// The properties of a PIM item as MAPI shows them. The result is keyed by property id.
pub fn to_props(class: &str, subject: &str, props: &Value, named: &NamedMap) -> PropMap {
    to_props_with(class, subject, props, named, &Links::new())
}

/// The message entry ids of the contacts (by item row) the members of a distribution list point at.
pub type Links = std::collections::HashMap<i64, Vec<u8>>;

/// The item rows of the contacts a distribution list names as members.
pub fn member_contacts(props: &Value) -> Vec<i64> {
    props.get("members").and_then(Value::as_array).into_iter().flatten().take(20_000).filter_map(|m| m.get("contact_item").and_then(Value::as_i64)).collect()
}

/// [`to_props`] with the entry ids of the contacts a distribution list contains (`links`).
pub fn to_props_with(class: &str, subject: &str, props: &Value, named: &NamedMap, links: &Links) -> PropMap {
    let mut m = PropMap::new();
    let mut put = |id: Option<u16>, v: Option<PropValue>| {
        if let (Some(id), Some(v)) = (id, v) {
            m.insert(id, v);
        }
    };
    let body_value = |b: &Option<Body>| -> Option<PropValue> { b.as_ref().and_then(|b| text(&b.as_plain())) };
    // An HTML body is also PidTagHtml, and PidTagNativeBody says which one is stored.
    let html_value = |b: &Option<Body>| -> Option<PropValue> {
        b.as_ref().filter(|b| b.kind == BodyKind::Html && !b.text.is_empty()).map(|b| PropValue::Binary(b.text.replace("\r\n", "\n").replace('\n', "\r\n").into_bytes()))
    };
    let native_value = |b: &Option<Body>| -> Option<PropValue> {
        b.as_ref().filter(|b| !b.text.is_empty()).map(|b| PropValue::I32(if b.kind == BodyKind::Html { 3 } else { 1 }))
    };
    match kind_of(class) {
        Some(Kind::Appointment) => {
            let c = CalendarItem::from_props(props);
            put(Some(0x0037), text(subject).or_else(|| text(&c.subject)));
            put(Some(0x1000), body_value(&c.body));
            put(Some(0x1013), html_value(&c.body));
            put(Some(0x1016), native_value(&c.body));
            put(Some(0x0060), c.start.map(time));
            put(Some(0x0061), c.end.map(time));
            put(named_id(named, &nd::LID_APPOINTMENT_START_WHOLE), c.start.map(time));
            put(named_id(named, &nd::LID_APPOINTMENT_END_WHOLE), c.end.map(time));
            put(named_id(named, &nd::LID_COMMON_START), c.start.map(time));
            put(named_id(named, &nd::LID_COMMON_END), c.end.map(time));
            put(named_id(named, &nd::LID_LOCATION), text(&c.location));
            if let (Some(a), Some(b)) = (c.start, c.end) {
                put(named_id(named, &nd::LID_APPOINTMENT_DURATION), Some(PropValue::I32((b - a).num_minutes().clamp(0, i64::from(i32::MAX)) as i32)));
            }
            put(named_id(named, &nd::LID_APPOINTMENT_SEQUENCE), Some(PropValue::I32(c.sequence as i32)));
            put(named_id(named, &nd::LID_APPOINTMENT_SUB_TYPE), Some(PropValue::Bool(c.all_day)));
            put(named_id(named, &nd::LID_BUSY_STATUS), Some(PropValue::I32(c.busy.eas() as i32)));
            // The calendar item says
            // whether it is a received meeting (AppointmentStateFlags), the mailbox's answer (ResponseType: a meeting of
            // its own is the organizer's), whether an answer is asked, and who organizes it.
            put(named_id(named, &nd::LID_APPOINTMENT_STATE_FLAGS), Some(PropValue::I32(c.eas_meeting_status() as i32)));
            let response = match c.my_response {
                _ if c.eas_meeting_status() == 0 => 0,
                _ if !c.is_received => ResponseStatus::Organizer.eas(),
                Some(r) if r != ResponseStatus::Unknown => r.eas(),
                _ => ResponseStatus::NotResponded.eas(),
            };
            put(named_id(named, &nd::LID_RESPONSE_STATUS), Some(PropValue::I32(response as i32)));
            if c.eas_meeting_status() != 0 {
                let requested = c.response_requested != Some(false);
                put(Some(0x0063), Some(PropValue::Bool(requested)));
                put(Some(0x0C17), Some(PropValue::Bool(requested)));
                put(named_id(named, &nd::LID_F_INVITED), Some(PropValue::Bool(!c.is_received && c.meeting_request_sent)));
                if c.recurrence.is_none() {
                    put(named_id(named, &nd::LID_RECURRING), Some(PropValue::Bool(false)));
                }
                if c.is_received {
                    put(named_id(named, &nd::LID_INTENDED_BUSY_STATUS), c.extra.get("intended_busy").and_then(Value::as_str).and_then(intended_busy).map(PropValue::I32));
                }
                if let Some(o) = c.organizer.as_ref().filter(|o| !o.email.is_empty()) {
                    let name = if o.name.is_empty() { &o.email } else { &o.name };
                    for [n, kind, address, entry, key, smtp] in [[0x0042u16, 0x0064, 0x0065, 0x0041, 0x003B, 0x5D02], [0x0C1A, 0x0C1E, 0x0C1F, 0x0C19, 0x0C1D, 0x5D01]] {
                        put(Some(n), text(name));
                        put(Some(kind), text("SMTP"));
                        put(Some(address), text(&o.email));
                        put(Some(entry), Some(PropValue::Binary(pv::one_off_entry_id(name, "SMTP", &o.email))));
                        put(Some(key), Some(PropValue::Binary(pv::smtp_search_key(&o.email))));
                        put(Some(smtp), text(&o.email));
                    }
                }
                let (to, cc) = attendee_strings(&c);
                put(named_id(named, &nd::LID_ALL_ATTENDEES_STRING), Some(PropValue::Unicode([to.as_str(), cc.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("; "))));
                put(named_id(named, &nd::LID_TO_ATTENDEES_STRING), Some(PropValue::Unicode(to)));
                put(named_id(named, &nd::LID_CC_ATTENDEES_STRING), Some(PropValue::Unicode(cc)));
            }
            put(named_id(named, &nd::LID_REMINDER_SET), Some(PropValue::Bool(c.reminder_minutes.is_some())));
            put(named_id(named, &nd::LID_REMINDER_DELTA), Some(PropValue::I32(c.reminder_minutes.map_or(15, |m| m as i32))));
            put(Some(0x0036), Some(PropValue::I32(c.sensitivity.eas() as i32)));
            let goid = c
                .global_object_id
                .as_deref()
                .and_then(|g| ex_cal::goid::GlobalObjectId::from_base64(g).ok())
                .or_else(|| (!c.uid.is_empty()).then(|| ex_cal::goid::GlobalObjectId::from_uid(&c.uid)));
            if let Some(g) = goid {
                put(named_id(named, &nd::LID_GLOBAL_OBJECT_ID), Some(PropValue::Binary(g.to_bytes())));
                put(named_id(named, &nd::LID_CLEAN_GLOBAL_OBJECT_ID), Some(PropValue::Binary(g.clean().to_bytes())));
            }
            put(Some(0x0017), Some(PropValue::I32(c.importance.eas() as i32)));
            put(named_id(named, &nd::LID_ATTENDEE_CRITICAL_CHANGE), c.attendee_critical_change.map(time));
            put(named_id(named, &nd::LID_OWNER_CRITICAL_CHANGE), c.dtstamp.map(time));
            if let (Some(start), Some(m)) = (c.start, c.reminder_minutes) {
                put(named_id(named, &nd::LID_REMINDER_TIME), Some(time(start - chrono::Duration::minutes(i64::from(m)))));
            }
            if !c.categories.is_empty() {
                put(named_id(named, &nd::NAME_KEYWORDS), Some(PropValue::MvUnicode(c.categories.clone())));
            }
            if c.recurrence.is_some()
                && let Ok(r) = ex_cal::mapi_recur::MapiProps::of(&c, Utc::now())
            {
                put(named_id(named, &nd::LID_APPOINTMENT_RECUR), Some(PropValue::Binary(r.blob)));
                put(named_id(named, &nd::LID_RECURRING), Some(PropValue::Bool(true)));
                put(named_id(named, &nd::LID_RECURRENCE_TYPE), Some(PropValue::I32(r.recurrence_type)));
                put(named_id(named, &nd::LID_RECURRENCE_PATTERN), text(&r.pattern_text));
                put(named_id(named, &nd::LID_CLIP_START), Some(time(r.clip_start)));
                put(named_id(named, &nd::LID_CLIP_END), Some(time(r.clip_end)));
                put(named_id(named, &nd::LID_TIME_ZONE_STRUCT), Some(PropValue::Binary(r.tz_struct.to_vec())));
                put(named_id(named, &nd::LID_TIME_ZONE_DESCRIPTION), text(&r.tz_description));
                for d in [&nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_RECUR, &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_START_DISPLAY, &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_END_DISPLAY] {
                    put(named_id(named, d), Some(PropValue::Binary(r.tz_definition.clone())));
                }
                put(named_id(named, &nd::LID_START_RECURRENCE_DATE), Some(PropValue::I32(r.start_recur_date)));
                put(named_id(named, &nd::LID_START_RECURRENCE_TIME), Some(PropValue::I32(r.start_recur_time)));
                put(Some(0x0060), Some(time(r.start)));
                put(Some(0x0061), Some(time(r.end)));
                put(named_id(named, &nd::LID_APPOINTMENT_START_WHOLE), Some(time(r.start)));
                put(named_id(named, &nd::LID_APPOINTMENT_END_WHOLE), Some(time(r.end)));
                put(named_id(named, &nd::LID_COMMON_START), Some(time(r.start)));
                put(named_id(named, &nd::LID_COMMON_END), Some(time(r.end)));
            }
        }
        Some(Kind::Contact) => {
            let c = Contact::from_props(props);
            let get = |key: &str| -> String {
                match key {
                    "display_name" => c.display_name.clone(),
                    "given_name" => c.given_name.clone(),
                    "surname" => c.surname.clone(),
                    "middle_name" => c.middle_name.clone(),
                    "prefix" => c.prefix.clone(),
                    "suffix" => c.suffix.clone(),
                    "nickname" => c.nickname.clone(),
                    "initials" => c.initials.clone(),
                    "company_name" => c.company_name.clone(),
                    "department" => c.department.clone(),
                    "job_title" => c.job_title.clone(),
                    "office_location" => c.office_location.clone(),
                    "profession" => c.profession.clone(),
                    "manager" => c.manager.clone(),
                    "assistant_name" => c.assistant_name.clone(),
                    "spouse_name" => c.spouse_name.clone(),
                    "web_page" => c.web_page.clone(),
                    _ => String::new(),
                }
            };
            put(Some(0x0037), text(subject));
            for (id, key) in CONTACT_TEXT {
                let v = get(key);
                put(Some(*id), text(&v));
            }
            if c.display_name.is_empty() {
                put(Some(0x3001), text(subject));
            }
            put(named_id(named, &nd::LID_FILE_UNDER), text(&c.file_as));
            put(Some(0x3A42), c.birthday.map(time));
            put(Some(0x3A41), c.anniversary.map(time));
            for (id, key) in CONTACT_PHONES {
                put(Some(*id), c.phones.get(*key).and_then(|v| text(v)));
            }
            for (d, key) in email_defs() {
                put(named_id(named, d), c.emails.get(key).and_then(|v| text(v)));
            }
            // A slot with an address is an SMTP one named after the address.
            for (key, ty, dn) in email_slot_defs() {
                if let Some(e) = c.emails.get(key) {
                    put(named_id(named, ty), text("SMTP"));
                    put(named_id(named, dn), text(e));
                }
            }
            for ((key, _, _), def) in email_slot_defs().into_iter().zip(email_original_entry_id_defs()) {
                if let Some(e) = c.emails.get(key).filter(|e| !e.is_empty()) {
                    put(named_id(named, def), Some(PropValue::Binary(dl_one_off(e, "SMTP", e))));
                }
            }
            if contact_photo(&c).is_some() {
                put(named_id(named, &nd::LID_HAS_PICTURE), Some(PropValue::Bool(true)));
            }
            let mapping = ["FileAsMapping", "ewsFileAsMapping"].iter().find_map(|k| c.extra.get(*k).and_then(Value::as_str)).and_then(file_as_id);
            put(named_id(named, &nd::LID_FILE_UNDER_ID), mapping.map(PropValue::I32));
            put(Some(0x3A58), (!c.children.is_empty()).then(|| PropValue::MvUnicode(c.children.clone())));
            for (kind, ids) in CONTACT_ADDRESSES {
                if let Some(a) = c.addresses.get(*kind) {
                    for (id, v) in ids.iter().zip([&a.street, &a.city, &a.state, &a.postal_code, &a.country]) {
                        put(Some(*id), text(v));
                    }
                }
            }
            put(named_id(named, &nd::LID_INSTANT_MESSAGING_ADDRESS), c.im.get("ImAddress1").and_then(|v| text(v)));
            put(Some(0x1000), body_value(&c.body));
            put(Some(0x1013), html_value(&c.body));
            put(Some(0x1016), native_value(&c.body));
            if !c.categories.is_empty() {
                put(named_id(named, &nd::NAME_KEYWORDS), Some(PropValue::MvUnicode(c.categories.clone())));
            }
        }
        Some(Kind::Task) => {
            let t = Task::from_props(props);
            put(Some(0x0037), text(subject).or_else(|| text(&t.subject)));
            put(Some(0x1000), body_value(&t.body));
            put(Some(0x1013), html_value(&t.body));
            put(Some(0x1016), native_value(&t.body));
            let local = |k: &str, utc: Option<DateTime<Utc>>| t.extra.get(k).and_then(serde_json::Value::as_str).and_then(|v| v.parse::<DateTime<Utc>>().ok()).filter(|_| utc.is_some()).or(utc);
            put(named_id(named, &nd::LID_TASK_START_DATE), local("local_start_date", t.start).map(time));
            put(named_id(named, &nd::LID_TASK_DUE_DATE), local("local_due_date", t.due).map(time));
            put(named_id(named, &nd::LID_COMMON_START), t.start.map(time));
            put(named_id(named, &nd::LID_COMMON_END), t.due.map(time));
            put(named_id(named, &nd::LID_TASK_COMPLETE), Some(PropValue::Bool(t.complete)));
            put(named_id(named, &nd::LID_TASK_DATE_COMPLETED), t.completed_at.map(time));
            let status = if t.complete { 2 } else { t.extra.get("ewsStatus").and_then(Value::as_str).and_then(|s| TASK_STATUS_NAMES.iter().position(|n| *n == s)).filter(|p| *p != 2).unwrap_or(0) };
            let percent = if t.complete {
                1.0
            } else if status == 0 {
                0.0
            } else {
                t.extra.get("ewsPercentComplete").and_then(Value::as_i64).map_or(0.0, |p| p.clamp(0, 99) as f64 / 100.0)
            };
            put(named_id(named, &nd::LID_TASK_STATUS), Some(PropValue::I32(status as i32)));
            put(named_id(named, &nd::LID_PERCENT_COMPLETE), Some(PropValue::F64(percent)));
            put(named_id(named, &nd::LID_TASK_ACTUAL_EFFORT), t.actual_work.map(|w| PropValue::I32(w.clamp(0, i64::from(i32::MAX)) as i32)));
            put(named_id(named, &nd::LID_TASK_ESTIMATED_EFFORT), t.total_work.map(|w| PropValue::I32(w.clamp(0, i64::from(i32::MAX)) as i32)));
            put(named_id(named, &nd::LID_TASK_VERSION), Some(PropValue::I32(t.change_count.max(1) as i32)));
            let recurring = t.recurrence.is_some();
            put(named_id(named, &nd::LID_TASK_F_RECURRING), Some(PropValue::Bool(recurring)));
            put(named_id(named, &nd::LID_IS_RECURRING), Some(PropValue::Bool(recurring)));
            if recurring {
                put(named_id(named, &nd::LID_TASK_DEAD_OCCURRENCE), Some(PropValue::Bool(false)));
                put(named_id(named, &nd::LID_TASK_RECURRENCE), task_recurrence_blob(&t).map(PropValue::Binary));
            }
            put(Some(0x0017), Some(PropValue::I32(t.importance.eas() as i32)));
            put(Some(0x0036), Some(PropValue::I32(t.sensitivity.eas() as i32)));
            // Completing a task writes ReminderIsSet false and keeps the reminder time (`Task.SetStatusCompletedAsSingle`).
            put(named_id(named, &nd::LID_REMINDER_SET), Some(PropValue::Bool(t.reminder.is_some() && !t.reminder_off)));
            put(named_id(named, &nd::LID_REMINDER_TIME), t.reminder.map(time));
            if !t.categories.is_empty() {
                put(named_id(named, &nd::NAME_KEYWORDS), Some(PropValue::MvUnicode(t.categories.clone())));
            }
        }
        Some(Kind::Note) => {
            let n = Note::from_props(props);
            put(Some(0x0037), text(subject).or_else(|| text(&n.subject)));
            put(Some(0x1000), body_value(&n.body));
            put(Some(0x1013), html_value(&n.body));
            put(Some(0x1016), native_value(&n.body));
            if !n.categories.is_empty() {
                put(named_id(named, &nd::NAME_KEYWORDS), Some(PropValue::MvUnicode(n.categories.clone())));
            }
        }
        None if is_dist_list(class) => m = dist_list_props(subject, props, named, links),
        None => {
            if let Some(info) = props.get(ex_assist::meeting::KEY).and_then(|v| serde_json::from_value::<ex_assist::meeting::MeetingInfo>(v.clone()).ok())
                && ex_assist::meeting::is_meeting_class(class)
            {
                m = meeting_props(class, &info, named);
            }
        }
    }
    m
}

/// The properties Exchange keeps on a meeting message from its calendar part (the `MeetingMessage` schema:
/// `CalendarItemProperties` copied to the message by the Calendar Attendant and by `CalendarItemBase.SendMeetingMessages`).
pub fn meeting_props(class: &str, info: &ex_assist::meeting::MeetingInfo, named: &NamedMap) -> PropMap {
    let mut m = PropMap::new();
    let mut put = |def: &NamedDef, v: Option<PropValue>| {
        if let (Some(id), Some(v)) = (named_id(named, def), v) {
            m.insert(id, v);
        }
    };
    let goid = |s: &str| ex_cal::goid::GlobalObjectId::from_base64(s).ok().map(|g| PropValue::Binary(g.to_bytes()));
    put(&nd::LID_GLOBAL_OBJECT_ID, goid(&info.global_object_id));
    put(&nd::LID_CLEAN_GLOBAL_OBJECT_ID, goid(&info.clean_global_object_id));
    put(&nd::LID_MEETING_TYPE, Some(PropValue::I32(info.meeting_type as i32)));
    put(&nd::LID_APPOINTMENT_START_WHOLE, info.start_whole.map(time));
    put(&nd::LID_APPOINTMENT_END_WHOLE, info.end_whole.map(time));
    put(&nd::LID_LOCATION, text(&info.location));
    put(&nd::LID_IS_RECURRING, Some(PropValue::Bool(info.is_recurring)));
    put(&nd::LID_APPOINTMENT_SUB_TYPE, Some(PropValue::Bool(info.is_all_day)));
    put(&nd::LID_APPOINTMENT_SEQUENCE, Some(PropValue::I32(info.appointment_sequence as i32)));
    put(&nd::LID_APPOINTMENT_SEQUENCE_TIME, info.appointment_sequence_time.map(time));
    if info.counter_proposal {
        put(&nd::LID_APPOINTMENT_COUNTER_PROPOSAL, Some(PropValue::Bool(true)));
        put(&nd::LID_APPOINTMENT_PROPOSED_START_WHOLE, info.proposed_start.map(time));
        put(&nd::LID_APPOINTMENT_PROPOSED_END_WHOLE, info.proposed_end.map(time));
    }
    if let Some(r) = info.response_status {
        put(&nd::LID_RESPONSE_STATUS, i32::try_from(r).ok().map(PropValue::I32));
    }
    // A request and a cancellation carry the meeting's state (1 meeting, 2 received, 4 cancelled) and what
    // VEvent.SetDefaultProperties / PromoteContents / PromoteAttendees give the item of a calendar part.
    let class = class.to_ascii_lowercase();
    let request = class.starts_with("ipm.schedule.meeting.request");
    let cancellation = class.starts_with("ipm.schedule.meeting.canceled");
    if request || cancellation {
        put(&nd::LID_APPOINTMENT_STATE_FLAGS, Some(PropValue::I32(if request { 3 } else { 7 })));
        put(&nd::LID_APPOINTMENT_MESSAGE_CLASS, text("IPM.Appointment"));
        put(&nd::LID_WHERE, text(&info.location));
        put(&nd::LID_RECURRING, Some(PropValue::Bool(info.is_recurring)));
        if let (Some(a), Some(b)) = (info.start_whole, info.end_whole) {
            put(&nd::LID_APPOINTMENT_DURATION, Some(PropValue::I32((b - a).num_minutes().clamp(0, i64::from(i32::MAX)) as i32)));
        }
    }
    if request {
        put(&nd::LID_F_INVITED, Some(PropValue::Bool(true)));
        put(&nd::LID_INTENDED_BUSY_STATUS, info.intended_busy.as_deref().and_then(intended_busy).map(PropValue::I32));
        put(&nd::LID_TO_ATTENDEES_STRING, Some(PropValue::Unicode(info.to_attendees.clone())));
        put(&nd::LID_CC_ATTENDEES_STRING, Some(PropValue::Unicode(info.cc_attendees.clone())));
        put(&nd::LID_ALL_ATTENDEES_STRING, Some(PropValue::Unicode([info.to_attendees.as_str(), info.cc_attendees.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("; "))));
        // PidTagResponseRequested and PidTagReplyRequested.
        m.insert(0x0063, PropValue::Bool(info.response_requested));
        m.insert(0x0C17, PropValue::Bool(info.response_requested));
    }
    m
}

/// `BusyType` of an iCalendar `X-MICROSOFT-CDO-INTENDEDSTATUS` value.
fn intended_busy(v: &str) -> Option<i32> {
    ["FREE", "TENTATIVE", "BUSY", "OOF", "WORKINGELSEWHERE"].iter().position(|n| n.eq_ignore_ascii_case(v)).map(|p| p as i32)
}

/// The names of the required and of the optional attendees, as PidLidToAttendeesString / CcAttendeesString list them.
fn attendee_strings(c: &CalendarItem) -> (String, String) {
    let of = |kind: ex_pim::AttendeeKind| {
        c.attendees.iter().filter(|a| a.kind == kind && a.response != ResponseStatus::Organizer).map(|a| if a.name.is_empty() { a.email.as_str() } else { a.name.as_str() }).collect::<Vec<_>>().join("; ")
    };
    (of(ex_pim::AttendeeKind::Required), of(ex_pim::AttendeeKind::Optional))
}

fn dl_one_off(name: &str, addr_type: &str, address: &str) -> Vec<u8> {
    const PROVIDER_ONE_OFF: [u8; 16] = [0x81, 0x2B, 0x1F, 0xA4, 0xBE, 0xA3, 0x10, 0x19, 0x9D, 0x6E, 0x00, 0xDD, 0x01, 0x0F, 0x54, 0x02];
    let mut v = 0u32.to_le_bytes().to_vec();
    v.extend_from_slice(&PROVIDER_ONE_OFF);
    v.extend_from_slice(&0x8001_0000u32.to_le_bytes());
    for s in [name, addr_type, address] {
        for u in s.encode_utf16() {
            v.extend_from_slice(&u.to_le_bytes());
        }
        v.extend_from_slice(&[0, 0]);
    }
    v
}

/// `StorageLimits.DistributionListMaxMembersPropertySize`: a list with more entry-id bytes goes to the stream.
const DL_MAX_MEMBERS_PROPERTY_SIZE: usize = 15000;
const DL_LEGACY_FAKE_ENTRY: &str = "This group contains more members than are supported when using Microsoft Office Outlook 2007 Service Pack 1 or an earlier version.";

/// `DistributionList.SerializeEntryIdsOnStream`: PidLidDistributionListStream.
fn dl_stream(main: &[Vec<u8>], one_off: &[Vec<u8>]) -> Vec<u8> {
    let sum = |l: &[Vec<u8>]| l.iter().map(Vec::len).sum::<usize>() as i32;
    let mut v = Vec::new();
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&0u16.to_le_bytes());
    v.extend_from_slice(&14000i32.to_le_bytes());
    v.extend_from_slice(&0i32.to_le_bytes());
    v.extend_from_slice(&(main.len() as i32).to_le_bytes());
    v.extend_from_slice(&sum(main).to_le_bytes());
    v.extend_from_slice(&sum(one_off).to_le_bytes());
    v.extend_from_slice(&0i32.to_le_bytes());
    for (a, b) in main.iter().zip(one_off) {
        for e in [a.as_slice(), b.as_slice(), &[]] {
            v.extend_from_slice(&(e.len() as i32).to_le_bytes());
            v.extend_from_slice(e);
        }
    }
    v.extend_from_slice(&[0; 8]);
    v
}

/// A private distribution list of a contacts folder (`IPM.DistList` with the members in the item's props, as EWS keeps
/// them) as MAPI shows it.
/// A member that is a contact in this mailbox has a store-linked entry id in `Members` (`StoreParticipantEntryId` in the
/// Windows Address Book envelope, `ParticipantEntryIdConsumer.DLMemberList`) and its one-off entry in `OneOffMembers`.
pub fn dist_list_props(subject: &str, props: &Value, named: &NamedMap, links: &Links) -> PropMap {
    let mut m = PropMap::new();
    let mut put = |id: Option<u16>, v: Option<PropValue>| {
        if let (Some(id), Some(v)) = (id, v) {
            m.insert(id, v);
        }
    };
    let get = |k: &str| props.get(k).and_then(Value::as_str).unwrap_or_default();
    let name = if get("display_name").is_empty() { subject } else { get("display_name") };
    put(Some(0x0037), text(subject).or_else(|| text(name)));
    put(Some(0x3001), text(name));
    put(named_id(named, &nd::LID_FILE_UNDER), text(if get("file_as").is_empty() { name } else { get("file_as") }));
    put(named_id(named, &nd::LID_DISTRIBUTION_LIST_NAME), text(name));
    let body = props.get("body").map(|b| serde_json::from_value::<Body>(b.clone()).ok()).unwrap_or_default();
    put(Some(0x1000), body_text(&body));
    put(Some(0x1016), body.as_ref().filter(|b| !b.text.is_empty()).map(|b| PropValue::I32(if b.kind == BodyKind::Html { 3 } else { 1 })));
    let cats: Vec<String> = props.get("categories").and_then(Value::as_array).map(|a| a.iter().filter_map(|c| c.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    if !cats.is_empty() {
        put(named_id(named, &nd::NAME_KEYWORDS), Some(PropValue::MvUnicode(cats)));
    }
    let mut mains: Vec<Vec<u8>> = Vec::new();
    let mut entries: Vec<Vec<u8>> = props
        .get("members")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .take(20_000)
        .filter_map(|mem| {
            let s = |k: &str| mem.get(k).and_then(Value::as_str).unwrap_or_default();
            let (n, e) = (s("name"), s("email"));
            if n.is_empty() && e.is_empty() {
                return None;
            }
            let ty = if s("routing_type").is_empty() { "SMTP" } else { s("routing_type") };
            let one_off = dl_one_off(if n.is_empty() { e } else { n }, ty, if e.is_empty() { "Unknown" } else { e });
            let linked = mem.get("contact_item").and_then(Value::as_i64).and_then(|row| links.get(&row));
            mains.push(match linked {
                Some(id) => {
                    let mut v = 0u32.to_le_bytes().to_vec();
                    v.extend_from_slice(&[0xC0, 0x91, 0xAD, 0xD3, 0x51, 0x9D, 0xCF, 0x11, 0xA4, 0xA9, 0x00, 0xAA, 0x00, 0x47, 0xFA, 0xA4]);
                    v.push(0x03 | 0x40 | 0x80);
                    v.extend_from_slice(id);
                    v
                }
                None => one_off.clone(),
            });
            Some(one_off)
        })
        .collect();
    if entries.is_empty() {
        return m;
    }
    // `ComputeCRC.Compute` chained over the member entry ids.
    let checksum = mains.iter().fold(0u32, |crc, e| crate::view::compute_crc(crc, e));
    put(named_id(named, &nd::LID_DISTRIBUTION_LIST_CHECKSUM), Some(PropValue::I32(checksum as i32)));
    if mains.iter().map(Vec::len).sum::<usize>() > DL_MAX_MEMBERS_PROPERTY_SIZE || entries.iter().map(Vec::len).sum::<usize>() > DL_MAX_MEMBERS_PROPERTY_SIZE {
        put(named_id(named, &nd::LID_DISTRIBUTION_LIST_STREAM), Some(PropValue::Binary(dl_stream(&mains, &entries))));
        let fake = vec![dl_one_off(DL_LEGACY_FAKE_ENTRY, "Unknown", "Unknown")];
        put(named_id(named, &nd::LID_DISTRIBUTION_LIST_MEMBERS), Some(PropValue::MvBinary(fake.clone())));
        put(named_id(named, &nd::LID_DISTRIBUTION_LIST_ONE_OFF_MEMBERS), Some(PropValue::MvBinary(fake)));
    } else {
        put(named_id(named, &nd::LID_DISTRIBUTION_LIST_MEMBERS), Some(PropValue::MvBinary(mains)));
        put(named_id(named, &nd::LID_DISTRIBUTION_LIST_ONE_OFF_MEMBERS), Some(PropValue::MvBinary(std::mem::take(&mut entries))));
    }
    m
}

fn body_text(b: &Option<Body>) -> Option<PropValue> {
    b.as_ref().and_then(|b| text(&b.as_plain()))
}

/// Result of [`apply`].
#[derive(Debug, Clone)]
pub struct Applied {
    pub subject: String,
    pub props: Value,
    /// Property ids absorbed into the model (they must not be kept in the overlay as well).
    pub consumed: Vec<u16>,
}

fn string_of(v: &PropValue) -> Option<String> {
    match v {
        PropValue::Unicode(s) => Some(s.clone()),
        PropValue::Str8(b) => Some(String::from_utf8_lossy(b).into_owned()),
        _ => None,
    }
}

fn time_of(v: &PropValue) -> Option<DateTime<Utc>> {
    match v {
        PropValue::SysTime(t) => pv::from_filetime(*t),
        _ => None,
    }
}

fn int_of(v: &PropValue) -> Option<i64> {
    match v {
        PropValue::I32(x) => Some(i64::from(*x)),
        PropValue::I16(x) => Some(i64::from(*x)),
        PropValue::I64(x) => Some(*x),
        PropValue::Bool(b) => Some(i64::from(*b)),
        _ => None,
    }
}

fn bool_of(v: &PropValue) -> Option<bool> {
    match v {
        PropValue::Bool(b) => Some(*b),
        other => int_of(other).map(|n| n != 0),
    }
}

fn list_of(v: &PropValue) -> Option<Vec<String>> {
    match v {
        PropValue::MvUnicode(l) => Some(l.clone()),
        PropValue::MvStr8(l) => Some(l.iter().map(|b| String::from_utf8_lossy(b).into_owned()).collect()),
        _ => None,
    }
}

/// Stores a client-written `PidLidAppointmentRecur` in the model and absorbs the properties derived from it.
/// A blob the model cannot hold (Hijri and other calendars) or that does not parse stays in the overlay untouched.
fn apply_recurrence(c: &mut CalendarItem, set: &PropMap, named: &NamedMap, consumed: &mut Vec<u16>) {
    use ex_cal::tz::{Zone, wire};
    let Some(blob) = named_id(named, &nd::LID_APPOINTMENT_RECUR).and_then(|id| set.get(&id).map(|v| (id, v))) else { return };
    let PropValue::Binary(bytes) = blob.1 else { return };
    let bin = |d: &NamedDef| match named_id(named, d).and_then(|id| set.get(&id)) {
        Some(PropValue::Binary(b)) => Some(b.clone()),
        _ => None,
    };
    let rules = bin(&nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_RECUR)
        .and_then(|b| wire::parse_tz_definition(&b).ok())
        .or_else(|| bin(&nd::LID_TIME_ZONE_STRUCT).and_then(|b| wire::parse_timezone_struct(&b).ok()));
    let zone = match &rules {
        Some(r) => Zone::from_rules_matched(r),
        None => Zone::for_item(c),
    };
    let Ok(parsed) = ex_cal::mapi_recur::Blob::parse(bytes) else { return };
    let mut item = c.clone();
    if let Some(r) = &rules {
        if zone.iana_name().is_some() {
            item.timezone = Some(zone.windows_name().unwrap_or_else(|| zone.name()));
            item.time_zone_rules = None;
        } else {
            item.timezone = Some(if r.name.is_empty() { "Customized Time Zone".to_owned() } else { r.name.clone() });
            item.time_zone_rules = Some(r.clone());
        }
    }
    if parsed.apply_to_item(&mut item, &zone).is_err() {
        return;
    }
    *c = item;
    for d in [
        &nd::LID_APPOINTMENT_RECUR,
        &nd::LID_RECURRING,
        &nd::LID_RECURRENCE_TYPE,
        &nd::LID_RECURRENCE_PATTERN,
        &nd::LID_CLIP_START,
        &nd::LID_CLIP_END,
        &nd::LID_TIME_ZONE_STRUCT,
        &nd::LID_TIME_ZONE_DESCRIPTION,
        &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_RECUR,
        &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_START_DISPLAY,
        &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_END_DISPLAY,
        &nd::LID_START_RECURRENCE_DATE,
        &nd::LID_START_RECURRENCE_TIME,
    ] {
        if let Some(id) = named_id(named, d) {
            consumed.push(id);
        }
    }
}

/// Takes out of `deleted` the other names of a field that `set` writes: [`apply`] takes them one after the other.
pub fn keep_written_fields(deleted: &mut Vec<u16>, set: &PropMap, named: &NamedMap) {
    let ids = |fixed: &[u16], defs: &[&crate::named::NamedDef]| fixed.iter().copied().chain(defs.iter().filter_map(|d| named.id_of(d))).collect::<Vec<u16>>();
    for same in [
        ids(&[0x0060], &[&nd::LID_APPOINTMENT_START_WHOLE, &nd::LID_COMMON_START]),
        ids(&[0x0061], &[&nd::LID_APPOINTMENT_END_WHOLE, &nd::LID_COMMON_END]),
        ids(&[0x0037, 0x0E1D, 0x003D], &[]),
        ids(&[0x1000, 0x1013, 0x1009], &[]),
    ] {
        if same.iter().any(|id| set.contains_key(id)) {
            deleted.retain(|id| !same.contains(id));
        }
    }
}

/// Applies set and deleted properties to the model of an existing (or new, `props` null) PIM item.
pub fn apply(class: &str, subject: &str, props: &Value, set: &PropMap, deleted: &[u16], named: &NamedMap) -> Applied {
    let mut consumed: Vec<u16> = Vec::new();
    let mut subject = subject.to_owned();
    // A property touched by the client: set value, or "cleared" (None) when deleted.
    let touched = |id: u16| -> Option<Option<&PropValue>> {
        if let Some(v) = set.get(&id) {
            Some(Some(v))
        } else if deleted.contains(&id) {
            Some(None)
        } else {
            None
        }
    };
    // Outlook writes the body of an item it edits as PidTagHtml (a stream) when the item is HTML; it is the item's body
    // then, as the store keeps one native body. and PidTagBody follows from it.
    let html_body: Option<Option<Body>> = match touched(0x1013) {
        Some(v) => {
            consumed.push(0x1013);
            let text = match v {
                Some(PropValue::Binary(b)) => Some(pv::html_text(b, set.get(&0x3FDE).and_then(int_of))),
                Some(PropValue::Unicode(t)) => Some(t.clone()),
                _ => None,
            };
            Some(text.filter(|t| !t.is_empty()).map(|t| Body { kind: BodyKind::Html, text: t }))
        }
        None => None,
    };
    let mut take = |id: Option<u16>| -> Option<Option<PropValue>> {
        let id = id?;
        let t = touched(id)?;
        consumed.push(id);
        Some(t.cloned())
    };
    let body_of = |s: &str, html: bool| Body { kind: if html { BodyKind::Html } else { BodyKind::Text }, text: s.to_owned() };
    let props_out = match kind_of(class) {
        Some(Kind::Appointment) => {
            let mut c = CalendarItem::from_props(props);
            if let Some(v) = take(Some(0x0037)) {
                subject = v.as_ref().and_then(string_of).unwrap_or_default();
                c.subject = subject.clone();
            }
            let plain = take(Some(0x1000));
            if let Some(b) = html_body.clone() {
                c.body = b;
            } else if let Some(v) = plain {
                c.body = v.as_ref().and_then(string_of).filter(|s| !s.is_empty()).map(|s| body_of(&s, false));
            }
            for id in [Some(0x0060), named_id(named, &nd::LID_APPOINTMENT_START_WHOLE), named_id(named, &nd::LID_COMMON_START)] {
                if let Some(v) = take(id) {
                    c.start = v.as_ref().and_then(time_of);
                }
            }
            for id in [Some(0x0061), named_id(named, &nd::LID_APPOINTMENT_END_WHOLE), named_id(named, &nd::LID_COMMON_END)] {
                if let Some(v) = take(id) {
                    c.end = v.as_ref().and_then(time_of);
                }
            }
            if let Some(v) = take(named_id(named, &nd::LID_LOCATION)) {
                c.location = v.as_ref().and_then(string_of).unwrap_or_default();
            }
            if let Some(v) = take(named_id(named, &nd::LID_APPOINTMENT_SUB_TYPE)) {
                c.all_day = v.as_ref().and_then(bool_of).unwrap_or(false);
            }
            if let Some(v) = take(named_id(named, &nd::LID_BUSY_STATUS)) {
                c.busy = v.as_ref().and_then(int_of).map_or(BusyStatus::Busy, BusyStatus::from_eas);
            }
            let reminder_set = take(named_id(named, &nd::LID_REMINDER_SET));
            let delta = take(named_id(named, &nd::LID_REMINDER_DELTA));
            take(named_id(named, &nd::LID_REMINDER_TIME));
            if let Some(Some(v)) = delta.as_ref()
                && let Some(n) = int_of(v)
                && n >= 0
                && c.reminder_minutes.is_some()
            {
                c.reminder_minutes = Some(n as u32);
            }
            if let Some(v) = reminder_set {
                let on = v.as_ref().and_then(bool_of).unwrap_or(false);
                if !on {
                    c.reminder_minutes = None;
                } else if c.reminder_minutes.is_none() {
                    let d = delta.flatten().as_ref().and_then(int_of).unwrap_or(15);
                    c.reminder_minutes = Some(d.clamp(0, i64::from(u32::MAX)) as u32);
                }
            }
            if let Some(v) = take(Some(0x0036)) {
                c.sensitivity = v.as_ref().and_then(int_of).map_or(Sensitivity::Normal, Sensitivity::from_eas);
            }
            if let Some(v) = take(Some(0x0017)) {
                c.importance = v.as_ref().and_then(int_of).map_or(Importance::Normal, Importance::from_eas);
            }
            if let Some(v) = take(named_id(named, &nd::LID_ATTENDEE_CRITICAL_CHANGE)) {
                c.attendee_critical_change = v.as_ref().and_then(time_of);
            }
            if let Some(v) = take(named_id(named, &nd::LID_OWNER_CRITICAL_CHANGE)) {
                c.dtstamp = v.as_ref().and_then(time_of);
            }
            if let Some(v) = take(named_id(named, &nd::NAME_KEYWORDS)) {
                c.categories = v.as_ref().and_then(list_of).unwrap_or_default();
            }
            // Duration is derived from start and end; the sequence number is the model's.
            take(named_id(named, &nd::LID_APPOINTMENT_DURATION));
            if let Some(v) = take(named_id(named, &nd::LID_APPOINTMENT_SEQUENCE)) {
                c.sequence = v.as_ref().and_then(int_of).map_or(0, |n| n.clamp(0, i64::from(i32::MAX)) as u32);
            }
            // The identity is the item's own (derived from its uid); a client's value only names the uid of a new item.
            take(named_id(named, &nd::LID_CLEAN_GLOBAL_OBJECT_ID));
            if let Some(Some(PropValue::Binary(b))) = take(named_id(named, &nd::LID_GLOBAL_OBJECT_ID))
                && let Ok(g) = ex_cal::goid::GlobalObjectId::parse(&b)
                && c.global_object_id.is_none()
            {
                if c.uid.is_empty() {
                    c.uid = g.uid();
                }
                c.global_object_id = Some(g.to_base64());
            }
            if let Some(Some(v)) = take(named_id(named, &nd::LID_APPOINTMENT_STATE_FLAGS))
                && let Some(v) = int_of(&v)
            {
                c.set_eas_meeting_status(v);
            }
            if let Some(Some(v)) = take(named_id(named, &nd::LID_RESPONSE_STATUS)) {
                c.my_response = match int_of(&v) {
                    Some(1) => Some(ResponseStatus::Organizer),
                    Some(2) => Some(ResponseStatus::Tentative),
                    Some(3) => Some(ResponseStatus::Accepted),
                    Some(4) => Some(ResponseStatus::Declined),
                    Some(5) => Some(ResponseStatus::NotResponded),
                    _ => None,
                };
            }
            if let Some(Some(v)) = take(Some(0x0063)) {
                c.response_requested = bool_of(&v);
            }
            // Derived from the fields above and from the attendees.
            take(Some(0x0C17));
            for d in [&nd::LID_ALL_ATTENDEES_STRING, &nd::LID_TO_ATTENDEES_STRING, &nd::LID_CC_ATTENDEES_STRING] {
                take(named_id(named, d));
            }
            // The organizer, as the client copies it from the item it read: an SMTP address names it.
            if c.eas_meeting_status() != 0 {
                let of = |id: u16| set.get(&id).and_then(string_of).filter(|s| !s.is_empty());
                if let Some(email) = [0x5D02, 0x0065].into_iter().filter_map(of).find(|a| a.contains('@')) {
                    let name = of(0x0042).unwrap_or_default();
                    c.organizer = Some(ex_pim::Person { name, email });
                    for id in [0x0042, 0x0064, 0x0065, 0x0041, 0x003B, 0x5D02, 0x0C1A, 0x0C1E, 0x0C1F, 0x0C19, 0x0C1D, 0x5D01] {
                        take(Some(id));
                    }
                }
            }
            apply_recurrence(&mut c, set, named, &mut consumed);
            if c.uid.is_empty() {
                c.uid = format!("{}@mapi", uuid::Uuid::new_v4());
            }
            c.to_props()
        }
        Some(Kind::Contact) => {
            let mut c = Contact::from_props(props);
            if let Some(v) = take(Some(0x0037)) {
                subject = v.as_ref().and_then(string_of).unwrap_or_default();
            }
            for (id, key) in CONTACT_TEXT {
                if let Some(v) = take(Some(*id)) {
                    let s = v.as_ref().and_then(string_of).unwrap_or_default();
                    match *key {
                        "display_name" => c.display_name = s,
                        "given_name" => c.given_name = s,
                        "surname" => c.surname = s,
                        "middle_name" => c.middle_name = s,
                        "prefix" => c.prefix = s,
                        "suffix" => c.suffix = s,
                        "nickname" => c.nickname = s,
                        "initials" => c.initials = s,
                        "company_name" => c.company_name = s,
                        "department" => c.department = s,
                        "job_title" => c.job_title = s,
                        "office_location" => c.office_location = s,
                        "profession" => c.profession = s,
                        "manager" => c.manager = s,
                        "assistant_name" => c.assistant_name = s,
                        "spouse_name" => c.spouse_name = s,
                        "web_page" => c.web_page = s,
                        _ => {}
                    }
                }
            }
            if let Some(v) = take(named_id(named, &nd::LID_FILE_UNDER)) {
                c.file_as = v.as_ref().and_then(string_of).unwrap_or_default();
            }
            if let Some(v) = take(Some(0x3A42)) {
                c.birthday = v.as_ref().and_then(time_of);
            }
            if let Some(v) = take(Some(0x3A41)) {
                c.anniversary = v.as_ref().and_then(time_of);
            }
            for (id, key) in CONTACT_PHONES {
                if let Some(v) = take(Some(*id)) {
                    match v.as_ref().and_then(string_of).filter(|s| !s.is_empty()) {
                        Some(s) => {
                            c.phones.insert((*key).to_owned(), s);
                        }
                        None => {
                            c.phones.remove(*key);
                        }
                    }
                }
            }
            for (d, key) in email_defs() {
                if let Some(v) = take(named_id(named, d)) {
                    match v.as_ref().and_then(string_of).filter(|s| !s.is_empty()) {
                        Some(s) => {
                            c.emails.insert(key.to_owned(), s);
                        }
                        None => {
                            c.emails.remove(key);
                        }
                    }
                }
            }
            // The address type and display name of an e-mail slot are derived; swallow what the client sends.
            for (_, ty, dn) in email_slot_defs() {
                take(named_id(named, ty));
                take(named_id(named, dn));
            }
            if let Some(v) = take(Some(0x3A58)) {
                c.children = v.as_ref().and_then(list_of).unwrap_or_default();
            }
            for (kind, ids) in CONTACT_ADDRESSES {
                let mut a: PostalAddress = c.addresses.get(*kind).cloned().unwrap_or_default();
                let mut any = false;
                for (n, id) in ids.iter().enumerate() {
                    if let Some(v) = take(Some(*id)) {
                        any = true;
                        let s = v.as_ref().and_then(string_of).unwrap_or_default();
                        match n {
                            0 => a.street = s,
                            1 => a.city = s,
                            2 => a.state = s,
                            3 => a.postal_code = s,
                            _ => a.country = s,
                        }
                    }
                }
                if any {
                    if a.is_empty() {
                        c.addresses.remove(*kind);
                    } else {
                        c.addresses.insert((*kind).to_owned(), a);
                    }
                }
            }
            if let Some(v) = take(named_id(named, &nd::LID_INSTANT_MESSAGING_ADDRESS)) {
                match v.as_ref().and_then(string_of).filter(|s| !s.is_empty()) {
                    Some(s) => {
                        c.im.insert("ImAddress1".into(), s);
                    }
                    None => {
                        c.im.remove("ImAddress1");
                    }
                }
            }
            let plain = take(Some(0x1000));
            if let Some(b) = html_body.clone() {
                c.body = b;
            } else if let Some(v) = plain {
                c.body = v.as_ref().and_then(string_of).filter(|s| !s.is_empty()).map(|s| body_of(&s, false));
            }
            if let Some(v) = take(named_id(named, &nd::NAME_KEYWORDS)) {
                c.categories = v.as_ref().and_then(list_of).unwrap_or_default();
            }
            if subject.is_empty() {
                subject = if !c.display_name.is_empty() {
                    c.display_name.clone()
                } else {
                    format!("{} {}", c.given_name, c.surname).trim().to_owned()
                };
            }
            c.to_props()
        }
        Some(Kind::Task) => {
            let mut t = Task::from_props(props);
            if let Some(v) = take(Some(0x0037)) {
                subject = v.as_ref().and_then(string_of).unwrap_or_default();
                t.subject = subject.clone();
            }
            let plain = take(Some(0x1000));
            if let Some(b) = html_body.clone() {
                t.body = b;
            } else if let Some(v) = plain {
                t.body = v.as_ref().and_then(string_of).filter(|s| !s.is_empty()).map(|s| body_of(&s, false));
            }
            if let Some(v) = take(named_id(named, &nd::LID_TASK_START_DATE)) {
                t.start = v.as_ref().and_then(time_of);
                t.extra.remove("local_start_date");
            }
            if let Some(v) = take(named_id(named, &nd::LID_TASK_DUE_DATE)) {
                t.due = v.as_ref().and_then(time_of);
                t.extra.remove("local_due_date");
            }
            let status = take(named_id(named, &nd::LID_TASK_STATUS));
            let complete = take(named_id(named, &nd::LID_TASK_COMPLETE));
            let percent = take(named_id(named, &nd::LID_PERCENT_COMPLETE));
            if let Some(v) = complete {
                t.complete = v.as_ref().and_then(bool_of).unwrap_or(false);
            } else if let Some(Some(v)) = status.as_ref() {
                t.complete = int_of(v) == Some(2);
            } else if let Some(Some(PropValue::F64(p))) = percent.as_ref() {
                t.complete = *p >= 1.0;
            }
            if let Some(v) = take(named_id(named, &nd::LID_TASK_DATE_COMPLETED)) {
                t.completed_at = v.as_ref().and_then(time_of);
            }
            // The status and percentage of an unfinished task live next to the model (`ewsStatus`, `ewsPercentComplete`),
            // where EWS keeps them.
            if !t.complete {
                if let Some(Some(v)) = status.as_ref()
                    && let Some(name) = int_of(v).and_then(|i| usize::try_from(i).ok()).and_then(|i| TASK_STATUS_NAMES.get(i))
                {
                    t.extra.insert("ewsStatus".into(), Value::String((*name).to_owned()));
                }
                if let Some(Some(PropValue::F64(p))) = percent.as_ref() {
                    t.extra.insert("ewsPercentComplete".into(), Value::from((p * 100.0).round().clamp(0.0, 100.0) as i64));
                }
            }
            for (def, work) in [(&nd::LID_TASK_ACTUAL_EFFORT, true), (&nd::LID_TASK_ESTIMATED_EFFORT, false)] {
                if let Some(v) = take(named_id(named, def)) {
                    let minutes = v.as_ref().and_then(int_of).filter(|m| *m >= 0);
                    if work {
                        t.actual_work = minutes;
                    } else {
                        t.total_work = minutes;
                    }
                }
            }
            if let Some(v) = take(named_id(named, &nd::LID_TASK_VERSION)) {
                t.change_count = v.as_ref().and_then(int_of).and_then(|c| u32::try_from(c).ok()).unwrap_or(0);
            }
            if let Some(v) = take(Some(0x0017)) {
                t.importance = v.as_ref().and_then(int_of).map_or(Importance::Normal, Importance::from_eas);
            }
            if let Some(v) = take(Some(0x0036)) {
                t.sensitivity = v.as_ref().and_then(int_of).map_or(Sensitivity::Normal, Sensitivity::from_eas);
            }
            take(named_id(named, &nd::LID_REMINDER_SET));
            if let Some(v) = take(named_id(named, &nd::LID_REMINDER_TIME)) {
                t.reminder = v.as_ref().and_then(time_of);
            }
            if let Some(v) = take(named_id(named, &nd::NAME_KEYWORDS)) {
                t.categories = v.as_ref().and_then(list_of).unwrap_or_default();
            }
            t.to_props()
        }
        Some(Kind::Note) => {
            let mut n = Note::from_props(props);
            if let Some(v) = take(Some(0x0037)) {
                subject = v.as_ref().and_then(string_of).unwrap_or_default();
                n.subject = subject.clone();
            }
            let plain = take(Some(0x1000));
            if let Some(b) = html_body.clone() {
                n.body = b;
            } else if let Some(v) = plain {
                n.body = v.as_ref().and_then(string_of).filter(|s| !s.is_empty()).map(|s| body_of(&s, false));
            }
            if let Some(v) = take(named_id(named, &nd::NAME_KEYWORDS)) {
                n.categories = v.as_ref().and_then(list_of).unwrap_or_default();
            }
            n.last_modified = Some(Utc::now());
            n.to_props()
        }
        None => props.clone(),
    };
    consumed.sort_unstable();
    consumed.dedup();
    Applied { subject, props: props_out, consumed }
}

// ---- exception attachments -------------------------------------------------------------------------------------

/// Content type marking an attachment that stands for a modified occurrence of a series (never on the wire).
pub const EXCEPTION_ATTACHMENT: &str = "application/x-exmail-exception";

/// Message class of the embedded message of an exception attachment.
pub const EXCEPTION_CLASS: &str = "IPM.OLE.CLASS.{00061055-0000-0000-C000-000000000046}";

pub fn is_exception_attachment(a: &crate::mimeview::Att) -> bool {
    a.is_message && a.content_type == EXCEPTION_ATTACHMENT
}

/// The original start (unix seconds) an exception attachment stands for.
pub fn exception_original(a: &crate::mimeview::Att) -> Option<i64> {
    is_exception_attachment(a).then(|| a.data.as_slice().try_into().ok().map(i64::from_be_bytes)).flatten()
}

/// The wall-clock time in the series' zone, as a time stamp (`TimeZoneHelper.AssignLocalTimeToUtc`).
fn local_as_utc(zone: &ex_cal::Zone, t: DateTime<Utc>) -> DateTime<Utc> {
    zone.to_local(t).and_utc()
}

/// The attachments of a series with modified occurrences: one embedded message per exception, hidden, named
/// "Untitled", with the exception's start and end as wall-clock times of the series' zone.
pub fn exception_attachments(props: &Value) -> Vec<(u32, crate::mimeview::Att, PropMap)> {
    let c = CalendarItem::from_props(props);
    if c.recurrence.is_none() {
        return Vec::new();
    }
    let zone = ex_cal::Zone::for_item(&c);
    let mut out = Vec::new();
    for e in &c.exceptions {
        let (Some(original), Some(start), Some(end)) = (e.original_start, e.start, e.end) else { continue };
        let mut extra = PropMap::new();
        extra.insert(0x3001, PropValue::Unicode("Untitled".into()));
        extra.insert(0x3702, PropValue::Binary(Vec::new()));
        extra.insert(0x370B, PropValue::I32(-1));
        extra.insert(0x3A0C, PropValue::Unicode("EnUs".into()));
        extra.insert(0x7FFA, PropValue::I32(0));
        extra.insert(0x7FFB, time(local_as_utc(&zone, start)));
        extra.insert(0x7FFC, time(local_as_utc(&zone, end)));
        extra.insert(0x7FFD, PropValue::I32(2));
        extra.insert(0x7FFE, PropValue::Bool(true));
        extra.insert(0x0E20, PropValue::I32(1024 + (e.subject.len() + e.location.len() + e.body.as_ref().map_or(0, |b| b.text.len())) as i32));
        let att = crate::mimeview::Att { content_type: EXCEPTION_ATTACHMENT.into(), is_message: true, data: original.timestamp().to_be_bytes().to_vec(), ..Default::default() };
        out.push((out.len() as u32, att, extra));
    }
    out
}

/// The embedded message of the exception whose original start is `original` (unix seconds): the series' item
/// with the exception's values and no recurrence, an appointment of its own.
pub fn exception_item(series: &ex_store::Item, original: i64) -> Option<ex_store::Item> {
    let c = CalendarItem::from_props(&series.props);
    let e = c.exceptions.iter().find(|e| e.original_start.is_some_and(|o| o.timestamp() == original))?;
    let occ = e.applied_to(&c);
    let mut item = series.clone();
    item.subject = occ.subject.clone();
    item.props = occ.to_props();
    item.blob = None;
    Some(item)
}

/// What the embedded message of an exception has besides the occurrence's own values (lab): that it is an exception,
/// not recurring, the original start, the clip dates and the zone definitions of the series.
pub fn exception_overlay(item: &ex_store::Item, original: i64, named: &NamedMap) -> PropMap {
    let mut m = PropMap::new();
    let mut put = |d: &NamedDef, v: PropValue| {
        if let Some(id) = named_id(named, d) {
            m.insert(id, v);
        }
    };
    let c = CalendarItem::from_props(&item.props);
    put(&nd::LID_IS_EXCEPTION, PropValue::Bool(true));
    put(&nd::LID_RECURRING, PropValue::Bool(false));
    if let Some(t) = DateTime::from_timestamp(original, 0) {
        put(&nd::LID_EXCEPTION_REPLACE_TIME, time(t));
    }
    if let (Some(s), Some(e)) = (c.start, c.end) {
        put(&nd::LID_CLIP_START, time(s));
        put(&nd::LID_CLIP_END, time(e));
    }
    // The zone definitions come from the series' pattern: `MapiProps` derives them from a recurring item.
    let mut series = c.clone();
    series.recurrence = Some(ex_pim::Recurrence { pattern: ex_pim::RecurrencePattern::Daily, interval: 1, range: ex_pim::RecurrenceRange::NoEnd, first_day_of_week: None });
    if let Ok(r) = ex_cal::mapi_recur::MapiProps::of(&series, Utc::now()) {
        for d in [&nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_START_DISPLAY, &nd::LID_APPOINTMENT_TIME_ZONE_DEFINITION_END_DISPLAY] {
            put(d, PropValue::Binary(r.tz_definition.clone()));
        }
    }
    m
}

/// Folds the embedded messages a client wrote for its exception attachments into the series' exceptions: the
/// body, sensitivity and categories (the rest of an exception comes with the recurrence blob). An attachment names
/// its exception by the start and end it carries (`PidTagExceptionStartTime` / `EndTime`).
pub fn apply_exception_messages(props: &mut Value, atts: &[(u32, crate::mimeview::Att, PropMap)], messages: &std::collections::HashMap<u32, PropMap>, named: &NamedMap) {
    if messages.is_empty() {
        return;
    }
    let mut c = CalendarItem::from_props(props);
    if c.recurrence.is_none() {
        return;
    }
    let zone = ex_cal::Zone::for_item(&c);
    let mut changed = false;
    for (num, _att, extra) in atts {
        let Some(m) = messages.get(num) else { continue };
        let (Some(PropValue::SysTime(s)), Some(PropValue::SysTime(e))) = (extra.get(&0x7FFB), extra.get(&0x7FFC)) else { continue };
        let (Some(s), Some(e)) = (pv::from_filetime(*s), pv::from_filetime(*e)) else { continue };
        let Some(x) = c.exceptions.iter_mut().find(|x| x.start.is_some_and(|t| local_as_utc(&zone, t) == s) && x.end.is_some_and(|t| local_as_utc(&zone, t) == e)) else { continue };
        if let Some(b) = m.get(&0x1013).and_then(|v| if let PropValue::Binary(b) = v { Some(pv::html_text(b, m.get(&0x3FDE).and_then(int_of))) } else { None }).filter(|t| !t.is_empty()) {
            x.body = Some(Body { kind: BodyKind::Html, text: b });
        } else if let Some(t) = m.get(&0x1000).and_then(string_of) {
            x.body = (!t.is_empty()).then_some(Body { kind: BodyKind::Text, text: t });
        }
        if let Some(v) = m.get(&0x0036).and_then(int_of) {
            x.sensitivity = Sensitivity::from_eas(v);
        }
        if let Some(PropValue::MvUnicode(k)) = named_id(named, &nd::NAME_KEYWORDS).and_then(|id| m.get(&id)) {
            x.categories = k.clone();
        }
        changed = true;
    }
    if changed {
        *props = c.to_props();
    }
}
