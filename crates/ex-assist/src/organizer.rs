//! The organizer's side: meeting requests, updates and cancellations sent from calendar operations.
//!
//! A request goes to every attendee as one iTIP
//! message; the delivery side turns it into a meeting message item for internal recipients
//! ([`crate::attendant`]) and the transport sends it as iMIP to external ones.

use crate::{Error, Host, MailboxInfo, Result, calendar, meeting, meeting::MeetingInfo, respond::Disposition};
use chrono::{DateTime, Utc};
use ex_cal::{ical::ExportOptions, itip};
use ex_pim::{CalendarItem, Person};
use ex_store::{Flags, FolderRole, Item, NewMessage};
use serde_json::json;

/// `SendMeetingInvitations`, `SendMeetingInvitationsOrCancellations` and `SendMeetingCancellations`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Send {
    None,
    OnlyToAll,
    OnlyToChanged,
    AllAndSaveCopy,
    ChangedAndSaveCopy,
}

impl Send {
    pub fn parse(s: &str) -> Option<Send> {
        Some(match s {
            "SendToNone" => Send::None,
            "SendOnlyToAll" => Send::OnlyToAll,
            "SendOnlyToChanged" => Send::OnlyToChanged,
            "SendToAllAndSaveCopy" => Send::AllAndSaveCopy,
            "SendToChangedAndSaveCopy" => Send::ChangedAndSaveCopy,
            _ => return None,
        })
    }
    pub fn sends(self) -> bool {
        self != Send::None
    }
    pub fn copy(self) -> bool {
        matches!(self, Send::AllAndSaveCopy | Send::ChangedAndSaveCopy)
    }
    pub fn to_all(self) -> bool {
        matches!(self, Send::OnlyToAll | Send::AllAndSaveCopy)
    }
}

fn others(c: &CalendarItem, org: &str) -> bool {
    c.attendees.iter().any(|a| !a.email.is_empty() && !a.email.eq_ignore_ascii_case(org))
}

fn organizer_of(mailbox: &MailboxInfo) -> Person {
    Person { name: mailbox.display_name.clone(), email: mailbox.address.clone() }
}

fn owned_by(c: &CalendarItem, mailbox: &MailboxInfo) -> bool {
    c.organizer.as_ref().is_some_and(|o| mailbox.owns(&o.email))
}

/// The messages of one operation. They go out only after the caller stored the organizer's item: a resource
/// answers within the same call, and its response must find the meeting (and its tracking) in the calendar.
#[derive(Default)]
pub struct Outbox(Vec<(itip::Message, bool, DateTime<Utc>, Option<ex_pim::Body>)>, Vec<meeting::Attachment>);

impl Outbox {
    /// A request carries the organizer's own body (the meeting request is a copy of the calendar item,
    /// body included); `None` keeps the generated description.
    fn push_with_body(&mut self, msg: itip::Message, copy: bool, now: DateTime<Utc>, body: Option<ex_pim::Body>) {
        if !msg.to.is_empty() {
            self.0.push((msg, copy, now, body));
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Attachments the requests carry (a cancellation has none): those of the calendar item unless the caller has others.
    pub fn attach(&mut self, attachments: Vec<meeting::Attachment>) {
        self.1 = attachments;
    }

    fn attach_files(&mut self, files: &[ex_pim::PimAttachment]) {
        self.1 = files.iter().map(meeting::Attachment::from_pim).collect();
    }

    /// Sends the messages (and the copies in Sent Items) for `mailbox`, acting as `acting`.
    pub async fn send(self, host: &dyn Host, mailbox: &MailboxInfo, acting: i64) -> Result<()> {
        for (msg, copy, now, body) in self.0 {
            let (text, html) = body_parts(body);
            let raw = meeting::compose(&msg, &mailbox.display_name, now, host.hostname(), text, html)?;
            let raw = if msg.method == ex_cal::ical::Method::Request { meeting::with_attachments(raw, &self.1) } else { raw };
            let raw = meeting::with_item_index(host.store(), mailbox.id, &msg, raw).await;
            host.send(acting, raw.clone(), msg.to.clone()).await.map_err(Error::Send)?;
            if copy {
                meeting::save_sent_copy(host.store(), mailbox.id, &raw, &msg).await?;
            } else {
                meeting::keep_unsaved(host.store(), acting, &raw, &msg).await;
            }
        }
        Ok(())
    }
}

/// The text and HTML parts a meeting message carries for the body of its calendar item.
fn body_parts(body: Option<ex_pim::Body>) -> (Option<String>, Option<String>) {
    match body {
        Some(b) if b.kind == ex_pim::BodyKind::Html => (Some(b.as_plain()), Some(b.text)),
        Some(b) => (Some(b.text), None),
        None => (None, None),
    }
}

async fn dispatch(host: &dyn Host, mailbox: &MailboxInfo, acting: i64, msg: itip::Message, copy: bool, now: DateTime<Utc>, body: Option<ex_pim::Body>) -> Result<()> {
    let mut out = Outbox::default();
    out.push_with_body(msg, copy, now, Some(body.unwrap_or_default()));
    out.send(host, mailbox, acting).await
}

/// A new calendar item with attendees: makes it a meeting of `mailbox` and sends the requests.
/// Returns the item to store and the messages to send once it is stored.
pub fn on_create(mailbox: &MailboxInfo, item: CalendarItem, mode: Send) -> Result<(CalendarItem, Outbox)> {
    let mut out = Outbox::default();
    if !others(&item, &mailbox.address) {
        return Ok((item, out));
    }
    let now = Utc::now();
    let mut prepared = itip::prepare_new(item, organizer_of(mailbox), now);
    if !mode.sends() {
        prepared.meeting_request_sent = false;
        return Ok((prepared, out));
    }
    let msg = itip::request(&prepared, false, &ExportOptions::new(now))?;
    out.push_with_body(msg, mode.copy(), now, Some(prepared.body.clone().unwrap_or_default()));
    out.attach_files(&prepared.attachments);
    Ok((prepared, out))
}

/// The organizer edits a meeting. `old` is the stored item, `edited` the item after the changes. Returns the
/// item to store (sequence number and response tracking updated when messages went out).
pub fn on_update(mailbox: &MailboxInfo, old: &CalendarItem, edited: CalendarItem, mode: Send) -> Result<(CalendarItem, Outbox)> {
    let org_owned = owned_by(old, mailbox) && old.is_meeting;
    if !org_owned {
        if old.organizer.is_none() && !old.is_received && !edited.is_received {
            // The first attendees of a plain appointment make it a meeting.
            return on_create(mailbox, edited, mode);
        }
        return Ok((edited, Outbox::default()));
    }
    if !mode.sends() {
        return Ok((edited, Outbox::default()));
    }
    let mut out = Outbox::default();
    let now = Utc::now();
    let org = mailbox.address.as_str();
    let added: Vec<String> = edited.attendees.iter().filter(|a| !a.email.eq_ignore_ascii_case(org) && !old.attendees.iter().any(|o| o.email.eq_ignore_ascii_case(&a.email))).map(|a| a.email.clone()).collect();
    let removed: Vec<_> = old.attendees.iter().filter(|a| !a.email.eq_ignore_ascii_case(org) && !edited.attendees.iter().any(|e| e.email.eq_ignore_ascii_case(&a.email))).cloned().collect();
    let critical = itip::is_critical_change(old, &edited);
    let to_all = mode.to_all() || critical;
    let mut updated = itip::prepare_update(old, edited, now);
    updated.organizer = old.organizer.clone();
    if !to_all {
        // Only the added attendees are asked again: the others keep their answers.
        for a in &mut updated.attendees {
            if let Some(o) = old.attendees.iter().find(|o| o.email.eq_ignore_ascii_case(&a.email)) {
                a.response = o.response;
            }
        }
    }
    if others(&updated, org) {
        let mut msg = itip::request(&updated, old.meeting_request_sent, &ExportOptions::new(now))?;
        if !to_all {
            msg.to = added;
        }
        out.push_with_body(msg, mode.copy(), now, Some(updated.body.clone().unwrap_or_default()));
        out.attach_files(&updated.attachments);
    }
    if !removed.is_empty() && old.meeting_request_sent {
        let mut gone = old.clone();
        gone.attendees = removed;
        let msg = itip::cancel(&gone, &ExportOptions::new(now))?;
        out.push_with_body(msg, mode.copy(), now, Some(old.body.clone().unwrap_or_default()));
    }
    Ok((updated, out))
}

/// The organizer edits one occurrence of a sent series: the attendees get a request for that occurrence only (the series'
/// request stays valid). `edited` is the series with the occurrence's exception; returns the series to store (sequence raised,
/// answers reset) and the request to send once it is stored.
pub fn on_update_occurrence(mailbox: &MailboxInfo, old: &CalendarItem, edited: CalendarItem, original_start: DateTime<Utc>, mode: Send) -> Result<(CalendarItem, Outbox)> {
    let mut out = Outbox::default();
    if !owned_by(old, mailbox) || !old.is_meeting || !mode.sends() {
        return Ok((edited, out));
    }
    let now = Utc::now();
    let mut updated = itip::prepare_update(old, edited, now);
    updated.organizer = old.organizer.clone();
    if !others(&updated, &mailbox.address) {
        return Ok((updated, out));
    }
    let mut msg = itip::request_occurrence(&updated, original_start, &ExportOptions::new(now))?;
    let exception = updated.exceptions.iter().find(|e| e.original_start == Some(original_start));
    if let Some(e) = exception
        && !e.subject.is_empty()
    {
        msg.subject = e.subject.clone();
    }
    let body = exception.and_then(|e| e.body.clone()).or_else(|| updated.body.clone()).unwrap_or_default();
    out.push_with_body(msg, mode.copy(), now, Some(body));
    out.attach_files(exception.map(|e| &e.attachments).filter(|a| !a.is_empty()).unwrap_or(&updated.attachments));
    Ok((updated, out))
}

/// The organizer deletes a meeting that was sent: the attendees get the cancellation.
pub async fn on_delete(host: &dyn Host, mailbox: &MailboxInfo, acting: i64, item: &CalendarItem, mode: Send) -> Result<bool> {
    if !mode.sends() || !item.meeting_request_sent || !owned_by(item, mailbox) || !others(item, &mailbox.address) {
        return Ok(false);
    }
    let now = Utc::now();
    let msg = itip::cancel(item, &ExportOptions::new(now))?;
    dispatch(host, mailbox, acting, msg, mode.copy(), now, item.body.clone()).await?;
    Ok(true)
}

/// The organizer deletes one occurrence of a sent series. Returns the series to store (sequence raised).
pub async fn on_delete_occurrence(host: &dyn Host, mailbox: &MailboxInfo, acting: i64, series: &CalendarItem, original_start: DateTime<Utc>, mode: Send) -> Result<CalendarItem> {
    let mut out = series.clone();
    if !out.deleted_occurrences.contains(&original_start) {
        out.exceptions.retain(|e| e.original_start != Some(original_start));
        out.deleted_occurrences.push(original_start);
    }
    if !mode.sends() || !series.meeting_request_sent || !owned_by(series, mailbox) || !others(series, &mailbox.address) {
        return Ok(out);
    }
    let now = Utc::now();
    let msg = itip::cancel_occurrence(series, original_start, &ExportOptions::new(now))?;
    out.sequence = series.sequence + 1;
    out.dtstamp = Some(now);
    dispatch(host, mailbox, acting, msg, mode.copy(), now, series.body.clone()).await?;
    Ok(out)
}

/// `CancelCalendarItem` (a response object of CreateItem): the organizer cancels the meeting. The cancellation goes
/// to the attendees as the disposition says (`SaveOnly` keeps it as a draft, returned), the calendar item moves to
/// Deleted Items. `body` is `NewBodyContent`: the text and whether it is HTML.
pub async fn cancel_item(host: &dyn Host, mailbox: &MailboxInfo, acting: i64, item: &Item, c: &CalendarItem, disposition: Disposition, body: Option<(String, bool)>) -> Result<Option<Item>> {
    let store = host.store();
    if c.is_received || c.organizer.as_ref().is_some_and(|o| !mailbox.owns(&o.email)) {
        return Err(Error::Invalid("ErrorCalendarIsNotOrganizer", "User must be an organizer for CancelCalendarItem action.".into()));
    }
    let now = Utc::now();
    let mut draft = None;
    if c.organizer.is_some() && others(c, &mailbox.address) {
        let msg = itip::cancel(c, &ExportOptions::new(now))?;
        // The cancellation copies the calendar item's body, `NewBodyContent` replaces it.
        let (text, html) = match body {
            Some((t, true)) => (None, Some(t)),
            Some((t, false)) => (Some(t), None),
            None => body_parts(Some(c.body.clone().unwrap_or_default())),
        };
        let raw = meeting::compose(&msg, &mailbox.display_name, now, host.hostname(), text, html)?;
        let raw = meeting::with_thread_index(raw, item.conv_index.as_deref());
        match disposition {
            Disposition::None => {}
            Disposition::SaveOnly => {
                let drafts = store.folder_by_role(mailbox.id, FolderRole::Drafts).await?;
                let mut mi = MeetingInfo::from_props(&msg.props);
                mi.calendar_processed = true;
                draft = Some(
                    store
                        .create_message(mailbox.id, drafts.id, NewMessage { item_class: msg.class.class_name().to_owned(), flags: Flags::DRAFT, raw: Some(raw), props: json!({ meeting::KEY: mi }), ..Default::default() })
                        .await?,
                );
            }
            Disposition::SendOnly | Disposition::SendAndSaveCopy => {
                host.send(acting, raw.clone(), msg.to.clone()).await.map_err(Error::Send)?;
                if disposition == Disposition::SendAndSaveCopy {
                    meeting::save_sent_copy(store, mailbox.id, &raw, &msg).await?;
                } else {
                    meeting::keep_unsaved(store, acting, &raw, &msg).await;
                }
            }
        }
    }
    calendar::to_deleted(store, mailbox.id, item).await?;
    Ok(draft)
}
