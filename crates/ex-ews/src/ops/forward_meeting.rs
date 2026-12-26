//! `ForwardItem` of a calendar item (the Forward of OWA's event form). A meeting is forwarded as its meeting request: the
//! draft is an `IPM.Schedule.Meeting.Request` that the compose view edits, and sending it sends the request of the calendar
//! item with what the draft says. An appointment gives a plain message that carries its body and attachments.

use super::items::item_ref_xml;
use crate::{
    Ctx,
    access::need,
    error::{EwsError, R},
    mime::{self, Att, MimeDoc, Person},
    props,
    render::{self, resolve_folder, resolve_item_id},
    send as submit,
    xml::Node,
};
use ex_assist::{Host, forward::Forward, meeting};
use ex_pim::{AttendeeKind, Body, BodyKind, CalendarItem};
use ex_store::{Flags, FolderRole, Item, NewMessage};
use serde_json::{Value, json};

/// The draft's note of the calendar item it forwards (its item id).
const KEY: &str = "forward_of";

/// The calendar item `id` names: the occurrence when the id is one occurrence's.
fn calendar_of(item: &Item, id: &str) -> R<CalendarItem> {
    let occurrence = crate::ids::decode(id)?.occurrence;
    let item = match occurrence {
        Some(t) => props::find_occurrence(item, Some(t), None).map_err(EwsError::new)?,
        None => item.clone(),
    };
    Ok(CalendarItem::from_props(&item.props))
}

/// `CreateItem` of a `ForwardItem` that references a calendar item.
pub async fn create(ctx: &Ctx, n: &Node, orig: &Item, disposition: &str, saved: Option<&Node>) -> R<String> {
    let reference = n.t("ReferenceItemId").and_then(|r| r.attr("Id")).unwrap_or_default();
    let cal = calendar_of(orig, reference)?;
    let given = |name: &str| n.t(name).map(render::parse_recipients);
    let body = draft_body(ctx, n, &cal, orig).await?;
    let attachments = cal.attachments.iter().map(meeting::Attachment::from_pim);
    let doc = MimeDoc {
        from: Some(Person { name: ctx.caller.display_name.clone(), email: ctx.caller.primary_address.clone() }),
        to: given("ToRecipients").unwrap_or_default(),
        cc: given("CcRecipients").unwrap_or_default(),
        bcc: given("BccRecipients").unwrap_or_default(),
        subject: super::respond::forward_subject(&cal.subject, n.t_text("Subject"), n.attr("SubjectPrefix")),
        html: (body.kind == BodyKind::Html).then(|| body.text.clone()),
        text: Some(body.as_plain()),
        attachments: attachments
            .map(|a| Att { size: a.data.len(), name: a.name, content_type: a.content_type, content_id: a.content_id, content_location: None, inline: a.inline, data: a.data, pim_id: String::new() })
            .collect(),
        message_id: Some(format!("{}@{}", uuid::Uuid::new_v4(), ctx.state.config.hostname)),
        date: Some(chrono::Utc::now().timestamp()),
        ..Default::default()
    };
    let raw = mime::build(&doc, true);
    let (class, props) = if cal.is_meeting {
        let request = ex_cal::itip::request(&cal, true, &ex_cal::ical::ExportOptions::new(chrono::Utc::now())).map_err(|_| EwsError::new("ErrorCorruptData"))?;
        let mut info = meeting::MeetingInfo::from_props(&request.props);
        info.calendar_processed = true;
        (request.class.class_name().to_owned(), json!({ meeting::KEY: info, KEY: reference }))
    } else {
        ("IPM.Note".to_owned(), json!({}))
    };
    let draft = match n.attr("UpdateResponseItemId") {
        Some(id) => resolve_item_id(ctx, id, None, need::EDIT).await.ok().filter(|(_, it, f)| it.flags.contains(Flags::DRAFT) && f.role() == Some(FolderRole::Drafts)),
        None => None,
    };
    let (sctx, item) = match draft {
        Some((dctx, d, _)) => {
            let item = dctx.store().replace_message_content(dctx.aid(), d.id, &raw).await?;
            (dctx, item)
        }
        None => {
            let (sctx, folder) = match saved.filter(|_| disposition == "SaveOnly") {
                Some(s) => resolve_folder(ctx, s, need::CREATE).await?,
                None => {
                    let own = ctx.own();
                    let f = own.store().folder_by_role(own.aid(), FolderRole::Drafts).await?;
                    (own, f)
                }
            };
            submit::check_write_quota(&sctx).await?;
            let new = NewMessage { item_class: class, flags: Flags(0).with(Flags::DRAFT).with(Flags::SEEN), raw: Some(raw), props, ..Default::default() };
            let item = sctx.store().create_message(sctx.aid(), folder.id, new).await?;
            (sctx, item)
        }
    };
    if disposition == "SaveOnly" {
        return Ok(item_ref_xml(&sctx, &item));
    }
    let only = disposition == "SendOnly";
    if !send(&sctx, &item, only).await? {
        let raw = sctx.store().item_content(&item).await?;
        let sent = submit::submit(&sctx, &raw).await?;
        if !only {
            submit::save_copy(&sctx.own(), &sent, None).await?;
            // The draft lives on as the sent copy (Exchange moves it): nothing for a hold to keep.
            sctx.store().destroy_item(sctx.aid(), item.id).await?;
        } else {
            sctx.store().purge_item(sctx.aid(), item.id).await?;
        }
    }
    Ok("<m:Items/>".to_owned())
}

/// The body of the draft: the note of the form, the header block of the item and its body.
async fn draft_body(ctx: &Ctx, n: &Node, cal: &CalendarItem, orig: &Item) -> R<Body> {
    let person = |name: &str, email: &str| Person { name: name.to_owned(), email: email.to_owned() };
    let of_kind = |k: AttendeeKind| cal.attendees.iter().filter(|a| a.kind == k).map(|a| person(&a.name, &a.email)).collect();
    let header = MimeDoc {
        from: cal.organizer.as_ref().map(|o| person(&o.name, &o.email)),
        date: Some(orig.received_at.timestamp()),
        to: of_kind(AttendeeKind::Required),
        cc: of_kind(AttendeeKind::Optional),
        subject: cal.subject.clone(),
        ..Default::default()
    };
    let zone = ctx.tz.zone();
    let mut extra = Vec::new();
    // A series has its pattern as "When", which is not written here.
    if let (Some(start), Some(end), None, false) = (cal.start, cal.end, &cal.recurrence, cal.all_day) {
        let (s, e) = (zone.to_local(start), zone.to_local(end));
        let day = |t: chrono::NaiveDateTime| t.format("%A, %B %-d, %Y %-I:%M %p").to_string();
        let until = if s.date() == e.date() { e.format("%-I:%M %p").to_string() } else { day(e) };
        extra.push(("When:", format!("{}-{until}.", day(s))));
    }
    extra.push(("Where:", cal.location.clone()));
    let (head_html, head_text) = super::respond::quote_header(&header, &extra, &*ctx.snapshot().await?, &zone, Some("h:mm tt"));
    let own = cal.body.clone().unwrap_or_default();
    let new = n.t("NewBodyContent");
    let note = new.map(|b| b.text.clone()).unwrap_or_default();
    Ok(if own.kind == BodyKind::Html || new.is_some_and(|b| b.attr("BodyType") == Some("HTML")) {
        let own = if own.kind == BodyKind::Html { own.text } else { ex_smtp::forward::escape(&own.text) };
        Body { kind: BodyKind::Html, text: format!("{note}{head_html}{own}") }
    } else {
        Body { kind: BodyKind::Text, text: format!("{note}\r\n{}\r\n{head_text}\r\n{}", "_".repeat(40), own.as_plain()) }
    })
}

/// Sends the draft of a meeting's forward; `false` for any other item.
pub async fn send(ctx: &Ctx, draft: &Item, no_copy: bool) -> R<bool> {
    let Some(reference) = draft.props.get(KEY).and_then(Value::as_str) else { return Ok(false) };
    let (tctx, orig, _) = resolve_item_id(ctx, reference, None, need::READ).await?;
    let mut cal = calendar_of(&orig, reference)?;
    let raw = ctx.store().item_content(draft).await?;
    let doc = mime::parse_item(&raw, &draft.item_class, true);
    cal.body = match doc.html {
        Some(text) => Some(Body { kind: BodyKind::Html, text }),
        None => doc.text.map(|text| Body { kind: BodyKind::Text, text }),
    };
    // The draft holds the attachments of the item and those added in the form.
    cal.attachments = doc
        .attachments
        .into_iter()
        .map(|a| {
            let is_message = a.content_type.eq_ignore_ascii_case("message/rfc822");
            meeting::Attachment { name: a.name, content_type: a.content_type, content_id: a.content_id, inline: a.inline, is_message, data: a.data }.to_pim()
        })
        .collect();
    let forwardees = doc.to.iter().chain(&doc.cc).chain(&doc.bcc).map(|p| (p.name.clone(), p.email.clone())).collect();
    let fw = Forward { forwardees, notes: None, importance: match doc.importance.as_deref() {
        Some("Low") => Some(0),
        Some("High") => Some(2),
        _ => None,
    }, subject: Some(doc.subject), no_copy };
    let h = super::meeting::host(&tctx).await?;
    let me = h.mailbox(tctx.aid()).ok_or_else(|| EwsError::new("ErrorNonExistentMailbox"))?;
    ex_assist::forward::forward_meeting(&h, &me, &cal, &fw).await.map_err(super::meeting::assist_error)?;
    // `forward_meeting` kept what was sent (the copy, or in Purges under a hold): the draft is not a second one.
    ctx.store().destroy_item(ctx.aid(), draft.id).await?;
    Ok(true)
}
