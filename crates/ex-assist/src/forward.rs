//! Forwarding a meeting (`ForwardCalendarEvent`, `CalendarItemBase.CreateForward`): the forwardees get the
//! meeting request of the calendar item, and the organizer, when somebody else forwards, gets a
//! `MeetingForwardNotification` that lists them.

use crate::{Error, Host, MailboxInfo, Result, meeting};
use chrono::{DateTime, Utc};
use ex_cal::{ical::ExportOptions, itip};
use ex_pim::{BodyKind, CalendarItem};

/// What the forwarding user supplies (`ForwardEventParameters`).
#[derive(Debug, Clone, Default)]
pub struct Forward {
    /// Name and SMTP address of each forwardee.
    pub forwardees: Vec<(String, String)>,
    /// The note above the meeting and whether it is HTML (`Notes`).
    pub notes: Option<(String, bool)>,
    /// `Importance` of the forward (0 low, 1 normal, 2 high); `None` keeps the meeting's.
    pub importance: Option<u8>,
    /// Subject of the forward when the forwarder wrote one (the draft of the compose form); else "FW: " and the meeting's.
    pub subject: Option<String>,
    /// `SendOnly`: no copy in Sent Items.
    pub no_copy: bool,
}

/// Whether `mailbox` may forward `item`.
// False for a meeting marked DoNotForward that the mailbox does not organize.
pub fn can_forward(mailbox: &MailboxInfo, item: &CalendarItem) -> bool {
    let do_not_forward = item.extra.get("do_not_forward").and_then(|v| v.as_bool()).unwrap_or(false);
    let organizer = item.organizer.as_ref().is_some_and(|o| mailbox.owns(&o.email));
    !(do_not_forward && item.is_meeting && !organizer)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn strip(html: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// Forwards the meeting `item` of `me` to the forwardees: a meeting request in Sent Items and at the forwardees, then the
/// notification to the organizer when `me` is not the organizer.
pub async fn forward_meeting(host: &dyn Host, me: &MailboxInfo, item: &CalendarItem, fw: &Forward) -> Result<()> {
    if !can_forward(me, item) {
        return Err(Error::Invalid("ErrorCalendarForwardActionNotAllowed", "Forwarding invitations for this meeting is not allowed.".into()));
    }
    let mut to: Vec<String> = vec![];
    for (_, address) in &fw.forwardees {
        if !address.is_empty() && !to.iter().any(|t| t.eq_ignore_ascii_case(address)) {
            to.push(address.clone());
        }
    }
    if to.is_empty() {
        return Err(Error::Invalid("ErrorInvalidArgument", "A message needs to have at least one recipient.".into()));
    }
    let now = Utc::now();
    let mut msg = itip::request(item, true, &ExportOptions::new(now))?;
    // The forward comes from the forwarder; the organizer stays the ORGANIZER of the calendar object.
    msg.from = me.address.clone();
    msg.to = to.clone();
    msg.subject = fw.subject.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| format!("FW: {}", item.subject));
    // The forward's body is the notes ahead of the item's body, in the format of the notes.
    let original = item.body.clone().unwrap_or_default();
    let (text, html) = match &fw.notes {
        Some((notes, true)) => {
            let rest = if original.kind == BodyKind::Html { original.text.clone() } else { format!("<pre>{}</pre>", escape(&original.text)) };
            (Some(format!("{}\r\n\r\n{}", strip(notes), original.as_plain())), Some(format!("{notes}<br>{rest}")))
        }
        Some((notes, false)) if original.kind == BodyKind::Html => {
            (Some(format!("{notes}\r\n\r\n{}", original.as_plain())), Some(format!("{}<br><br>{}", escape(notes).replace("\r\n", "<br>"), original.text)))
        }
        Some((notes, false)) => (Some(format!("{notes}\r\n\r\n{}", original.text)), None),
        None if original.kind == BodyKind::Html => (Some(original.as_plain()), Some(original.text.clone())),
        None => (Some(original.text.clone()), None),
    };
    let raw = meeting::compose(&msg, &me.display_name, now, host.hostname(), text, html)?;
    let raw = meeting::with_importance(raw, fw.importance);
    let raw = meeting::with_attachments(raw, &item.attachments.iter().map(meeting::Attachment::from_pim).collect::<Vec<_>>());
    host.send(me.id, raw.clone(), to).await.map_err(Error::Send)?;
    if fw.no_copy {
        meeting::keep_unsaved(host.store(), me.id, &raw, &msg).await;
    } else {
        meeting::save_sent_copy(host.store(), me.id, &raw, &msg).await?;
    }
    notify_organizer(host, me, item, &fw.forwardees, now).await
}

/// The `MeetingForwardNotification`: sent to the organizer of a meeting that somebody else forwarded.
async fn notify_organizer(host: &dyn Host, me: &MailboxInfo, item: &CalendarItem, forwardees: &[(String, String)], now: DateTime<Utc>) -> Result<()> {
    let Some(organizer) = item.organizer.as_ref().filter(|o| !o.email.is_empty()) else { return Ok(()) };
    if me.owns(&organizer.email) {
        return Ok(());
    }
    // The organizer's mailbox must be ours (`MFNAllowSendToExternalOrganizer` is off).
    let Some(target) = host.mailbox_for_address(&organizer.email) else { return Ok(()) };
    let subject = if item.subject.is_empty() { "No subject" } else { item.subject.as_str() };
    let when = match (item.start, item.end) {
        (Some(s), Some(e)) => format!("{} - {} (UTC)", s.format("%A, %B %-d, %Y %-I:%M %p"), e.format("%-I:%M %p")),
        _ => "No start time specified".to_owned(),
    };
    let me_link = format!("<a href=\"mailto:{}\">{}</a>&nbsp;", me.address, escape(&me.display_name));
    let mut rows = String::new();
    for (name, address) in forwardees {
        let shown = if name.is_empty() { address } else { name };
        rows.push_str(&format!("<tr><td width=\"29\">&nbsp;</td><td><a href=\"mailto:{address}\">{}</a>&nbsp;</td></tr>", escape(shown)));
    }
    let html = format!(
        "<html><head></head><body><b><font color=\"#000066\" size=\"3\" face=\"Arial\">Your meeting was forwarded</font></b><p>{me_link} has forwarded your meeting request to additional recipients.</p>\
         <table border=\"0\" cellpadding=\"2\"><tr><td width=\"29\">&nbsp;</td><td><b>Meeting</b></td></tr><tr><td width=\"29\">&nbsp;</td><td>{}</td></tr></table><br/>\
         <table border=\"0\" cellpadding=\"2\"><tr><td width=\"29\">&nbsp;</td><td><b>Meeting Time</b></td></tr><tr><td width=\"29\">&nbsp;</td><td>{when}</td></tr></table><br/>\
         <table border=\"0\" cellpadding=\"2\"><tr><td width=\"29\">&nbsp;</td><td><b>Recipients</b></td></tr>{rows}</table><br/>\
         <hr/><font size=\"1\" face=\"Arial\">Sent by Microsoft Exchange Server</font></body></html>",
        escape(subject)
    );
    let from = format!("\"{}\" <{}>", me.display_name.replace(['"', '\\', '\r', '\n'], ""), me.address);
    let raw = format!(
        "From: {from}\r\nTo: {}\r\nSubject: Meeting Forward Notification: {}\r\nDate: {}\r\nMessage-ID: <{}@{}>\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}\r\n",
        target.address,
        subject.replace(['\r', '\n'], " "),
        now.format("%a, %d %b %Y %H:%M:%S +0000"),
        uuid::Uuid::new_v4(),
        host.hostname()
    );
    // Not saved in Sent Items: the notification is a side effect of submission.
    host.send(me.id, raw.into_bytes(), vec![target.address]).await.map_err(Error::Send)
}
