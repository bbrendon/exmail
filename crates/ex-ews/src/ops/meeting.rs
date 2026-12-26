//! Meeting operations of EWS: the send attributes of CreateItem / UpdateItem / DeleteItem and the response
//! objects (`AcceptItem`, `TentativelyAcceptItem`, `DeclineItem`, `RemoveItem`). The processing is `ex-assist`.

use super::items::item_ref_xml;
use crate::{
    Ctx, access,
    error::{EwsError, R},
    render::resolve_item_id,
    xml::Node,
};
use access::need;
use chrono::{DateTime, NaiveDateTime, Utc};
use ex_assist::{
    MailboxInfo,
    organizer::Send,
    respond::{Answer, Disposition},
};
use ex_pim::ResponseStatus;

/// What the assistants need from the server.
pub async fn host(ctx: &Ctx) -> R<ex_smtp::assist::SmtpHost> {
    ex_smtp::assist::host(&ctx.state).await.map_err(|e| {
        tracing::error!(error = %e, "directory unavailable");
        EwsError::new("ErrorInternalServerError")
    })
}

/// The calendar owner as the assistants see it.
pub fn owner(h: &ex_smtp::assist::SmtpHost, ctx: &Ctx) -> R<MailboxInfo> {
    use ex_assist::Host;
    h.mailbox(ctx.aid()).ok_or_else(|| EwsError::new("ErrorNonExistentMailbox"))
}

pub fn assist_error(e: ex_assist::Error) -> EwsError {
    match e {
        ex_assist::Error::Store(e) => e.into(),
        ex_assist::Error::Invalid(code, m) => EwsError::msg(code, m),
        ex_assist::Error::Send(m) => {
            tracing::info!(error = %m, "meeting message not sent");
            EwsError::new("ErrorInvalidRecipients")
        }
        ex_assist::Error::Cal(e) => {
            tracing::info!(error = %e, "meeting message not built");
            EwsError::new("ErrorInvalidOperation")
        }
    }
}

/// The send attribute of the request, required for calendar items.
pub fn send_attribute(req: &Node, attr: &str, missing: &'static str, text: &str) -> R<Send> {
    match req.attr(attr).filter(|v| !v.is_empty()) {
        // An unknown value converts to SendToNone.
        Some(v) => Ok(Send::parse(v).unwrap_or(Send::None)),
        None => Err(EwsError::msg(missing, text)),
    }
}

pub fn require_invitations(req: &Node) -> R<Send> {
    let s = send_attribute(req, "SendMeetingInvitations", "ErrorSendMeetingInvitationsRequired", "SendMeetingInvitations attribute is required for CalendarItem.")?;
    // Create / delete know three values only.
    Ok(if matches!(s, Send::OnlyToChanged | Send::ChangedAndSaveCopy) { Send::None } else { s })
}

pub fn require_updates(req: &Node) -> R<Send> {
    send_attribute(req, "SendMeetingInvitationsOrCancellations", "ErrorSendMeetingInvitationsOrCancellationsRequired", "SendMeetingInvitationsOrCancellations attribute is required for CalendarItem.")
}

pub fn require_cancellations(req: &Node) -> R<Send> {
    let s = send_attribute(req, "SendMeetingCancellations", "ErrorSendMeetingCancellationsRequired", "SendMeetingCancellations attribute is required for CalendarItem.")?;
    Ok(if matches!(s, Send::OnlyToChanged | Send::ChangedAndSaveCopy) { Send::None } else { s })
}

fn parse_time(zone: &ex_cal::Zone, s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    DateTime::parse_from_rfc3339(s).map(|d| d.with_timezone(&Utc)).ok().or_else(|| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f").ok().map(|n| zone.local_to_utc(n)))
}

/// `AcceptItem`, `TentativelyAcceptItem` and `DeclineItem`.
pub async fn response_object(ctx: &Ctx, n: &Node, disposition: Option<&str>) -> R<String> {
    let status = match n.name.as_str() {
        "AcceptItem" => ResponseStatus::Accepted,
        "TentativelyAcceptItem" => ResponseStatus::Tentative,
        _ => ResponseStatus::Declined,
    };
    let zone = ctx.tz.zone();
    let time = |name| n.t_text(name).and_then(|s| parse_time(&zone, s));
    let (ps, pe) = (time("ProposedStart"), time("ProposedEnd"));
    if ps.is_some() != pe.is_some() {
        return Err(EwsError::msg("ErrorInvalidOperation", "The proposed new time is missing its start or end."));
    }
    let Some(disposition) = disposition else { return Err(EwsError::msg("ErrorMessageDispositionRequired", "MessageDisposition attribute is required for this operation.")) };
    let disposition = match disposition {
        "SaveOnly" => Disposition::SaveOnly,
        "SendOnly" => Disposition::SendOnly,
        "SendAndSaveCopy" => Disposition::SendAndSaveCopy,
        _ => return Err(EwsError::msg("ErrorInvalidRequest", "MessageDisposition is invalid.")),
    };
    let r = n.t("ReferenceItemId").ok_or_else(|| EwsError::new("ErrorInvalidIdMalformed"))?;
    let (tctx, item, _) = resolve_item_id(ctx, r.attr("Id").unwrap_or_default(), r.attr("ChangeKey"), need::EDIT).await?;
    let comment_html = n.t("Body").is_some_and(|b| b.attr("BodyType") == Some("HTML"));
    let answer = Answer { comment: n.t("Body").map(|b| b.trimmed().to_owned()).filter(|b| !b.is_empty()), comment_html, proposed: ps.zip(pe), ..Answer::new(status) };
    let h = host(ctx).await?;
    let done = ex_assist::respond::respond(&h, ctx.caller.id, tctx.aid(), &item, &answer, disposition).await.map_err(assist_error)?;
    Ok(match done.draft {
        Some(d) => item_ref_xml(&ctx.own(), &d),
        None => "<m:Items/>".to_owned(),
    })
}

/// `RemoveItem`: removes a cancelled meeting from the calendar.
pub async fn remove_item(ctx: &Ctx, n: &Node) -> R<String> {
    let r = n.t("ReferenceItemId").ok_or_else(|| EwsError::new("ErrorInvalidIdMalformed"))?;
    let (tctx, item, _) = resolve_item_id(ctx, r.attr("Id").unwrap_or_default(), r.attr("ChangeKey"), need::EDIT).await?;
    let h = host(ctx).await?;
    ex_assist::respond::remove_cancelled(&h, tctx.aid(), &item).await.map_err(assist_error)?;
    Ok("<m:Items/>".to_owned())
}

/// `CancelCalendarItem`: the organizer cancels a meeting; the cancellation goes out per `MessageDisposition` and the
/// calendar item moves to Deleted Items.
pub async fn cancel_calendar_item(ctx: &Ctx, n: &Node, disposition: Option<&str>) -> R<String> {
    let Some(disposition) = disposition else { return Err(EwsError::msg("ErrorMessageDispositionRequired", "MessageDisposition attribute is required for this operation.")) };
    let disposition = match disposition {
        "SaveOnly" => Disposition::SaveOnly,
        "SendOnly" => Disposition::SendOnly,
        "SendAndSaveCopy" => Disposition::SendAndSaveCopy,
        _ => return Err(EwsError::msg("ErrorInvalidRequest", "MessageDisposition is invalid.")),
    };
    let r = n.t("ReferenceItemId").ok_or_else(|| EwsError::new("ErrorInvalidIdMalformed"))?;
    let (tctx, item, _) = resolve_item_id(ctx, r.attr("Id").unwrap_or_default(), r.attr("ChangeKey"), need::EDIT).await?;
    // Lab: CancelCalendarItem is a write operation, the reference id must carry its ChangeKey.
    if r.attr("ChangeKey").is_none() {
        return Err(EwsError::msg("ErrorChangeKeyRequiredForWriteOperations", "ChangeKey is required for this operation."));
    }
    if !ex_assist::calendar::is_calendar_class(&item.item_class) {
        return Err(EwsError::msg("ErrorInvalidItemForOperationCancelItem", "Item type is invalid for CancelCalendarItem action."));
    }
    let body = n.t("NewBodyContent").map(|b| (b.trimmed().to_owned(), b.attr("BodyType") == Some("HTML"))).filter(|(t, _)| !t.is_empty());
    let h = host(ctx).await?;
    let owner = owner(&h, &tctx)?;
    let c = ex_pim::CalendarItem::from_props(&item.props);
    let draft = ex_assist::organizer::cancel_item(&h, &owner, ctx.caller.id, &item, &c, disposition, body).await.map_err(assist_error)?;
    Ok(match draft {
        Some(d) => item_ref_xml(&ctx.own(), &d),
        None => "<m:Items/>".to_owned(),
    })
}
