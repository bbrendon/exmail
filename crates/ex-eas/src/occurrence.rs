//! One occurrence of a recurring calendar item addressed by `AirSyncBase:InstanceId` in a Sync Change or Delete
//! (16.0+): the client edits or removes that occurrence, never the series.
//!
//! An instance that is no occurrence is Status 8 ("InvalidInstanceId"); deleting the
//! series' last occurrence is Status 13 ("LastOccurrenceDeletion").

use crate::{Class, Ctx, Fail, pim};
use chrono::{DateTime, Utc};
use ex_assist::organizer::{self, Send};
use ex_cal::series::Series;
use ex_pim::CalendarItem;
use ex_store::Item;
use ex_wbxml::Element;

/// Sync status of an instance that is no occurrence of the series.
const NOT_FOUND: i64 = 8;
/// Sync status of the deletion of a series' last occurrence.
const LAST_OCCURRENCE: i64 = 13;

/// The occurrence of `series` that `instance` names, with its original start.
fn occurrence_of(series: &CalendarItem, instance: DateTime<Utc>) -> Option<ex_cal::Occurrence> {
    Series::from_item(series).ok()?.occurrence_at(instance)
}

/// The occurrence as an item of its own: the series' values, overlaid by its exception when it has one.
fn occurrence_item(series: &CalendarItem, o: &ex_cal::Occurrence) -> CalendarItem {
    let mut occ = match o.exception.and_then(|i| series.exceptions.get(i)) {
        Some(e) => e.applied_to(series),
        None => {
            let mut x = series.clone();
            x.recurrence = None;
            x.exceptions.clear();
            x.deleted_occurrences.clear();
            x
        }
    };
    occ.start = Some(o.start);
    occ.end = Some(o.end);
    occ.all_day = o.all_day;
    occ
}

/// The appointment of a stored item with its `LastModifiedTime` (`item.modified_ms`) filled in; it is the `DTSTAMP` of the
/// iCalendar written for a meeting message when no critical-change time applies.
pub async fn calendar_of(ctx: &Ctx, item: &Item) -> CalendarItem {
    let mut c = CalendarItem::from_props(&item.props);
    c.last_modified = ctx.store().item_times(ctx.aid(), item.id).await.ok().map(|t| t.modified);
    c
}

/// Change: the client's values for the occurrence become (or replace) its exception. `Err` is the Sync status.
///
/// The answer also holds the attachments the client added (ClientId, index) and the occurrence's original start (the id of its event).
pub async fn change(ctx: &Ctx, item: &Item, instance: DateTime<Utc>, data: &Element) -> Result<Result<(Item, Vec<(String, String)>, DateTime<Utc>), i64>, Fail> {
    let old = calendar_of(ctx, item).await;
    let Some(o) = occurrence_of(&old, instance) else { return Ok(Err(NOT_FOUND)) };
    let base = occurrence_item(&old, &o).to_props();
    let (subject, props) = pim::from_app_data(Class::Calendar, data, Some(&base));
    let (props, added) = match crate::calatt::apply_to_props(&props, data, Some(&crate::calatt::event_id(item.id, Some(o.original_start)))) {
        Ok(r) => r,
        Err(status) => return Ok(Err(status)),
    };
    let mut edited = CalendarItem::from_props(&props);
    edited.subject = subject;
    let mut new = old.clone();
    new.exceptions.retain(|e| e.original_start != Some(o.original_start));
    new.exceptions.push(old.exception_of(&edited, o.original_start));
    new.exceptions.sort_by_key(|e| e.original_start);
    Ok(Ok((ctx.store().update_props(ctx.aid(), item.id, &item.subject, &new.to_props()).await?, added, o.original_start)))
}

/// Delete: the occurrence is removed from the series. The organizer of a sent meeting cancels it to the
/// attendees (Events.Cancel); an attendee's occurrence is declined without a reply, which takes it off the
/// calendar (Events.Respond Declined, SendResponse false). `Err` is the Sync status.
pub async fn delete(ctx: &Ctx, item: &Item, instance: DateTime<Utc>) -> Result<Result<Item, i64>, Fail> {
    let old = calendar_of(ctx, item).await;
    let Some(o) = occurrence_of(&old, instance) else { return Ok(Err(NOT_FOUND)) };
    let original = o.original_start;
    let mut new = old.clone();
    new.exceptions.retain(|e| e.original_start != Some(original));
    if !new.deleted_occurrences.contains(&original) {
        new.deleted_occurrences.push(original);
    }
    // Any occurrence left, from the series' first one on (bounded: recurrence expansion works on real dates).
    let from = o.original_start.min(new.start.unwrap_or(o.original_start)) - chrono::Duration::days(2);
    let to = DateTime::<Utc>::from_timestamp(253_370_764_800, 0).unwrap_or(from); // 9999-01-01
    let remaining = Series::from_item(&new).ok().is_some_and(|s| !s.occurrences_limited(from, to, 1).is_empty());
    if !remaining {
        return Ok(Err(LAST_OCCURRENCE));
    }
    if old.is_meeting && old.meeting_request_sent {
        let host = ex_smtp::assist::host(&ctx.state).await.map_err(|e| {
            tracing::error!(error = %e, "meeting host");
            Fail::SERVER_ERROR
        })?;
        if let Some(me) = ex_assist::Host::mailbox(&host, ctx.aid()) {
            new = organizer::on_delete_occurrence(&host, &me, ctx.aid(), &old, original, Send::AllAndSaveCopy).await.map_err(|e| {
                tracing::warn!(error = %e, "occurrence cancellation not sent");
                Fail::SERVER_ERROR
            })?;
        }
    }
    Ok(Ok(ctx.store().update_props(ctx.aid(), item.id, &item.subject, &new.to_props()).await?))
}

// ---------------------------------------------------------------------- the organizer's meeting messages (16.0+)

type Outgoing = (ex_smtp::assist::SmtpHost, organizer::Outbox, ex_assist::MailboxInfo);

/// A new calendar item with attendees at 16.0+ becomes a meeting of the account and its requests are sent.
pub async fn organizer_create(ctx: &Ctx, new: &mut ex_store::NewItem) -> Result<Option<Outgoing>, Fail> {
    if ctx.version < 160 {
        return Ok(None);
    }
    let host = meeting_host(ctx).await?;
    let Some(me) = ex_assist::Host::mailbox(&host, ctx.aid()) else { return Ok(None) };
    let (c, out) = organizer::on_create(&me, CalendarItem::from_props(&new.props), Send::AllAndSaveCopy).map_err(|e| {
        tracing::warn!(error = %e, "meeting request not prepared");
        Fail::SERVER_ERROR
    })?;
    new.props = c.to_props();
    Ok(Some((host, out, me)))
}

/// The organizer's Change of a sent meeting at 16.0+: the attendees get the update. Returns the item to store and the
/// messages to send afterwards.
pub async fn organizer_update(ctx: &Ctx, old: &CalendarItem, edited: CalendarItem) -> Result<Option<(CalendarItem, Outgoing)>, Fail> {
    if ctx.version < 160 {
        return Ok(None);
    }
    let host = meeting_host(ctx).await?;
    let Some(me) = ex_assist::Host::mailbox(&host, ctx.aid()) else { return Ok(None) };
    let mut edited = edited;
    edited.last_modified = edited.last_modified.or(old.last_modified);
    let (c, out) = organizer::on_update(&me, old, edited, Send::AllAndSaveCopy).map_err(|e| {
        tracing::warn!(error = %e, "meeting update not prepared");
        Fail::SERVER_ERROR
    })?;
    Ok(Some((c, (host, out, me))))
}

/// The organizer deletes a sent meeting at 16.0+: the attendees get the cancellation.
pub async fn organizer_delete(ctx: &Ctx, item: &Item) -> Result<(), Fail> {
    if ctx.version < 160 {
        return Ok(());
    }
    let c = calendar_of(ctx, item).await;
    if !(c.is_meeting && c.meeting_request_sent) {
        return Ok(());
    }
    let host = meeting_host(ctx).await?;
    if let Some(me) = ex_assist::Host::mailbox(&host, ctx.aid())
        && let Err(e) = organizer::on_delete(&host, &me, ctx.aid(), &c, Send::AllAndSaveCopy).await
    {
        tracing::warn!(error = %e, "meeting cancellation not sent");
    }
    Ok(())
}

/// Sends what an organizer operation prepared, once the item is stored. A failed send is logged, not reported.
pub async fn send_out(ctx: &Ctx, out: Outgoing) {
    let (host, outbox, me) = out;
    if let Err(e) = outbox.send(&host, &me, ctx.aid()).await {
        tracing::warn!(error = %e, "meeting messages not sent");
    }
}

async fn meeting_host(ctx: &Ctx) -> Result<ex_smtp::assist::SmtpHost, Fail> {
    ex_smtp::assist::host(&ctx.state).await.map_err(|e| {
        tracing::error!(error = %e, "meeting host");
        Fail::SERVER_ERROR
    })
}
