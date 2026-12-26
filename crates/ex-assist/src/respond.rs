//! The attendee's answers: accept, tentatively accept and decline a meeting (with or without sending the
//! response, with a body, with a proposed new time), and removal of a cancelled meeting.
//!
//! A request in the mailbox of a resource delegate (a copy forwarded for approval) is answered for the resource:
//! its calendar item is updated and the response goes out as the resource, on behalf.

use crate::{
    Error, Host, MailboxInfo, Result,
    attendant::{self, import_first},
    calendar::{self, Entry},
    meeting::{self, MeetingInfo},
};
use chrono::{DateTime, Utc};
use ex_cal::{
    Zone,
    ical::{ExportOptions, Method},
    imip,
    itip::{self, MeetingMessageClass, ProcessContext},
};
use ex_pim::ResponseStatus;
use ex_store::{Flags, FolderRole, Item, NewMessage};
use serde_json::json;

/// What the attendee answers.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: ResponseStatus,
    /// Body of the response.
    pub comment: Option<String>,
    /// `comment` is HTML.
    pub comment_html: bool,
    /// Proposed new time (start, end).
    pub proposed: Option<(DateTime<Utc>, DateTime<Utc>)>,
    /// Answers one occurrence of a recurring meeting (its original start): the series keeps its own response and the
    /// occurrence gets an exception.
    pub instance: Option<DateTime<Utc>>,
    /// Importance of the response message (0 low, 1 normal, 2 high)
    pub importance: Option<u8>,
}

impl Answer {
    pub fn new(status: ResponseStatus) -> Answer {
        Answer { status, comment: None, comment_html: false, proposed: None, instance: None, importance: None }
    }
}

/// `MessageDisposition` of the response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// The answer is recorded, no response message is made at all (ActiveSync without `SendResponse`).
    None,
    /// The response is kept as a draft in Drafts.
    SaveOnly,
    SendOnly,
    SendAndSaveCopy,
}

#[derive(Debug, Default)]
pub struct Done {
    /// The calendar item after the answer (`None`: declined, moved to Deleted Items).
    pub calendar: Option<Item>,
    /// The draft of the response (`SaveOnly`).
    pub draft: Option<Item>,
    /// A response message went out.
    pub sent: bool,
}

fn kind(s: ResponseStatus) -> &'static str {
    match s {
        ResponseStatus::Accepted => "Accept",
        ResponseStatus::Declined => "Decline",
        _ => "Tentative",
    }
}

fn invalid(code: &'static str, m: &str) -> Error {
    Error::Invalid(code, m.to_owned())
}

fn organizer_error(s: ResponseStatus) -> Error {
    match s {
        ResponseStatus::Accepted => invalid("ErrorCalendarIsOrganizerForAccept", "The organizer cannot accept their own meeting."),
        ResponseStatus::Declined => invalid("ErrorCalendarIsOrganizerForDecline", "The organizer cannot decline their own meeting."),
        _ => invalid("ErrorCalendarIsOrganizerForTentative", "The organizer cannot tentatively accept their own meeting."),
    }
}

fn cancelled_error(s: ResponseStatus) -> Error {
    match s {
        ResponseStatus::Accepted => invalid("ErrorCalendarIsCancelledForAccept", "Cannot accept a cancelled meeting."),
        ResponseStatus::Declined => invalid("ErrorCalendarIsCancelledForDecline", "Cannot decline a cancelled meeting."),
        _ => invalid("ErrorCalendarIsCancelledForTentative", "Cannot tentatively accept a cancelled meeting."),
    }
}

/// The calendar entry a reference item stands for in the calendar of `principal`; a request that was never
/// applied (processing off) creates it.
async fn target_entry(host: &dyn Host, owner: i64, principal: &MailboxInfo, reference: &Item) -> Result<Entry> {
    let store = host.store();
    let (folder, entries) = calendar::entries(store, principal.id).await?;
    if calendar::is_calendar_class(&reference.item_class) {
        return entries.into_iter().find(|e| e.item.id == reference.id).ok_or_else(|| invalid("ErrorItemNotFound", "The specified object was not found in the store."));
    }
    let raw = store.item_content(reference).await?;
    let ex = imip::extract(&raw)?;
    let cal = attendant::itip_calendar(&ex).ok_or_else(|| invalid("ErrorInvalidOperation", "The item is not a meeting message."))?;
    let now = Utc::now();
    let zone = Zone::utc();
    let imp = import_first(&cal, now, &zone).ok_or_else(|| invalid("ErrorItemNotFound", "The specified object was not found in the store."))?;
    let existing: Vec<_> = entries.iter().map(|e| e.cal.clone()).collect();
    if let Some(i) = itip::find_existing(&existing, &imp.item) {
        return Ok(entries[i].clone());
    }
    if owner != principal.id {
        return Err(invalid("ErrorItemNotFound", "The specified object was not found in the store."));
    }
    let addresses = principal.addresses();
    let mut ctx = ProcessContext::new(&addresses.iter().map(String::as_str).collect::<Vec<_>>(), now, zone);
    ctx.sender = ex.from.clone();
    ctx.attachments = meeting::files_of(&raw);
    for o in itip::process(&cal, &existing, &ctx) {
        if let itip::Action::Create(c) = o.action {
            let item = calendar::create_indexed(store, principal.id, folder.id, &c, reference.conv_index.clone()).await?;
            return Ok(Entry { cal: c, item });
        }
    }
    Err(invalid("ErrorItemNotFound", "The specified object was not found in the store."))
}

/// The attendee `acting` answers the meeting `reference` (a calendar item or a meeting request message of
/// mailbox `account`).
pub async fn respond(host: &dyn Host, acting: i64, account: i64, reference: &Item, answer: &Answer, disposition: Disposition) -> Result<Done> {
    let store = host.store();
    let mut principal = host.mailbox(account).ok_or_else(|| invalid("ErrorNonExistentMailbox", "Mailbox does not exist."))?;
    let info: Option<MeetingInfo> = meeting::info_of(reference);
    if let Some(rep) = info.as_ref().and_then(|i| i.represents.clone()).filter(|r| !principal.owns(r)) {
        let resource = host.mailbox_for_address(&rep).ok_or_else(|| invalid("ErrorItemNotFound", "The specified object was not found in the store."))?;
        if !host.delegates(resource.id).contains(&account) {
            return Err(invalid("ErrorAccessDenied", "Access is denied. Check credentials and try again."));
        }
        principal = resource;
    }
    if meeting::is_meeting_class(&reference.item_class) && reference.item_class.to_ascii_lowercase().starts_with("ipm.schedule.meeting.canceled") {
        return Err(invalid("ErrorInvalidOperation", "A cancelled meeting cannot be answered."));
    }
    let entry = target_entry(host, account, &principal, reference).await?;
    let c = &entry.cal;
    let status = answer.status;
    if !c.is_received && c.organizer.as_ref().is_none_or(|o| principal.owns(&o.email)) {
        return Err(organizer_error(status));
    }
    if c.is_cancelled {
        return Err(cancelled_error(status));
    }
    if info.as_ref().is_some_and(|i| i.out_of_date) {
        return Err(invalid("ErrorCalendarMeetingIsOutOfDateResponseNotProcessed", "The meeting has been updated; the response was not processed."));
    }
    let now = Utc::now();
    let opts = ExportOptions::new(now);
    let kind_of_body = if answer.comment_html { ex_pim::BodyKind::Html } else { ex_pim::BodyKind::Text };
    let body = answer.comment.clone().map(|text| ex_pim::Body { kind: kind_of_body, text });
    let plain = body.as_ref().map(ex_pim::Body::as_plain);
    let r = match answer.instance {
        Some(i) => itip::respond_occurrence(c, i, &principal.address, status, plain.as_deref(), &opts)?,
        None => itip::respond(c, &principal.address, status, plain.as_deref(), &opts)?,
    };
    let mut reply = r.reply.filter(|_| disposition != Disposition::None);
    if let (Some((s, e)), Some(_), None) = (answer.proposed, reply.as_ref(), answer.instance) {
        // The proposal goes with the answer's response type (MeetingResponse.SetTimeProposal on the response).
        reply = Some(itip::counter(c, &principal.address, status, s, e, plain.as_deref(), &opts)?);
    }
    let _ = kind(status);
    let mut done = Done::default();
    if r.remove_item && answer.instance.is_none() {
        calendar::to_deleted(store, principal.id, &entry.item).await?;
    } else {
        done.calendar = Some(calendar::save(store, principal.id, &entry.item, &r.item).await?);
    }
    if let Some(msg) = reply {
        let html = body.as_ref().filter(|b| b.kind == ex_pim::BodyKind::Html).map(|b| b.text.clone());
        let raw = meeting::compose(&msg, &principal.display_name, now, host.hostname(), Some(plain.clone().unwrap_or_default()), html)?;
        let raw = meeting::with_importance(raw, answer.importance);
        let raw = meeting::with_child_index(raw, entry.item.conv_index.as_deref(), now);
        match disposition {
            Disposition::None => {}
            Disposition::SaveOnly => {
                let drafts = store.folder_by_role(acting, FolderRole::Drafts).await?;
                let mut mi = MeetingInfo::from_props(&msg.props);
                mi.calendar_processed = true;
                done.draft = Some(
                    store
                        .create_message(acting, drafts.id, NewMessage { item_class: msg.class.class_name().to_owned(), flags: Flags::DRAFT, raw: Some(raw), props: json!({ meeting::KEY: mi }), ..Default::default() })
                        .await?,
                );
            }
            Disposition::SendOnly | Disposition::SendAndSaveCopy => {
                host.send(acting, raw.clone(), msg.to.clone()).await.map_err(Error::Send)?;
                done.sent = true;
                if disposition == Disposition::SendAndSaveCopy {
                    meeting::save_sent_copy(store, acting, &raw, &msg).await?;
                } else {
                    meeting::keep_unsaved(store, acting, &raw, &msg).await;
                }
            }
        }
    }
    // The request the answer is for leaves the Inbox.
    if meeting::is_meeting_class(&reference.item_class) {
        calendar::to_deleted(store, account, reference).await?;
    }
    Ok(done)
}

/// `RemoveItem`: takes a cancelled meeting off the calendar. `reference` is the cancellation message or the
/// cancelled calendar item.
pub async fn remove_cancelled(host: &dyn Host, account: i64, reference: &Item) -> Result<()> {
    let store = host.store();
    let principal = host.mailbox(account).ok_or_else(|| invalid("ErrorNonExistentMailbox", "Mailbox does not exist."))?;
    if calendar::is_calendar_class(&reference.item_class) {
        let c = ex_pim::CalendarItem::from_props(&reference.props);
        if !c.is_received && c.organizer.as_ref().is_none_or(|o| principal.owns(&o.email)) {
            return Err(invalid("ErrorCalendarIsOrganizerForRemove", "The organizer cannot remove their own meeting."));
        }
        if !c.is_cancelled {
            return Err(invalid("ErrorInvalidOperation", "Only a cancelled meeting can be removed."));
        }
        calendar::to_deleted(store, account, reference).await?;
        return Ok(());
    }
    if !reference.item_class.to_ascii_lowercase().starts_with("ipm.schedule.meeting.canceled") {
        return Err(invalid("ErrorInvalidOperation", "The item is not a meeting cancellation."));
    }
    let raw = store.item_content(reference).await?;
    let ex = imip::extract(&raw)?;
    if let Some(cal) = attendant::itip_calendar(&ex)
        && cal.method == Some(Method::Cancel)
        && let Some(imp) = import_first(&cal, Utc::now(), &Zone::utc())
    {
        let (_, entries) = calendar::entries(store, account).await?;
        let existing: Vec<_> = entries.iter().map(|e| e.cal.clone()).collect();
        if let Some(i) = itip::find_existing(&existing, &imp.item) {
            let e = &entries[i];
            if !e.cal.is_received && e.cal.organizer.as_ref().is_none_or(|o| principal.owns(&o.email)) {
                return Err(invalid("ErrorCalendarIsOrganizerForRemove", "The organizer cannot remove their own meeting."));
            }
            calendar::to_deleted(store, account, &e.item).await?;
        }
    }
    calendar::to_deleted(store, account, reference).await?;
    let _ = MeetingMessageClass::Canceled;
    Ok(())
}
