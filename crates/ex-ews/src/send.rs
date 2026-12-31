//! Sending: header fix-ups and hand-off to `ex_smtp::submit` (send-as check, local delivery, outbound queue).

use crate::{
    Ctx,
    error::{EwsError, R},
    mime,
};
use ex_smtp::SubmitError;
use ex_store::{Flags, FolderRole, Item};

/// Adds the MIME-Version header a stored message needs when the client left it out. From, Date and
/// Message-ID are added by `ex_smtp::submit` when the message is sent.
pub fn prepare(raw: &[u8]) -> Vec<u8> {
    if mime::header_value(raw, "MIME-Version").is_some() {
        raw.to_vec()
    } else {
        mime::prepend_headers(raw, &["MIME-Version: 1.0".to_owned()])
    }
}

/// Submits the message for delivery. Returns the message as it should be kept in Sent Items (headers
/// added by the submission, Bcc kept, converted like the delivered message).
pub async fn submit(ctx: &Ctx, raw: &[u8]) -> R<Vec<u8>> {
    submit_with_vote(ctx, raw, None).await
}

/// [`submit`] of a stored message: a vote it carries (`PidLidVerbResponse`, `PidTagReportTag`) goes along.
pub async fn submit_item(ctx: &Ctx, item_id: i64, raw: &[u8]) -> R<Vec<u8>> {
    let vote = ex_smtp::item_vote(&ctx.state, ctx.aid(), item_id).await;
    submit_with_vote(ctx, raw, vote).await
}

/// The vote the extended properties of a new message make: `PidLidVerbResponse` (PSETID_Common 0x8524) and `PidTagReportTag`.
pub fn vote_of_changes(changes: &[crate::extprops::Change]) -> Option<ex_smtp::Vote> {
    use crate::extprops::Change;
    use ex_rules::props::PropValue;
    let common = uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
    let mut response = None;
    let mut report_tag = Vec::new();
    for c in changes {
        if let Change::Set(uri, v) = c {
            match (uri.tag_id(), uri.named_key(), v) {
                (Some(0x0031), _, PropValue::Binary(b)) => report_tag = b.clone(),
                (_, Some(ex_store::NamedPropKey::Lid { guid, lid: 0x8524 }), PropValue::Unicode(s)) if guid == common && !s.is_empty() => response = Some(s.clone()),
                _ => {}
            }
        }
    }
    response.map(|response| ex_smtp::Vote { response, report_tag })
}

pub async fn submit_with_vote(ctx: &Ctx, raw: &[u8], vote: Option<ex_smtp::Vote>) -> R<Vec<u8>> {
    check_send_quota(ctx).await?;
    ex_smtp::submit_vote(&ctx.state, &ctx.caller, raw, &[], vote).await.map_err(|e| {
        tracing::info!(error = %e, "EWS send failed");
        match e {
            SubmitError::SendAsDenied => EwsError::new("ErrorSendAsDenied"),
            // Lab: a message without recipients is ErrorInvalidRecipients with the reason appended.
            SubmitError::NoRecipients => EwsError::msg("ErrorInvalidRecipients", "At least one recipient isn't valid., A message can't be sent because it contains no recipients."),
            SubmitError::InvalidRecipient(_) => EwsError::new("ErrorInvalidRecipients"),
            SubmitError::InvalidMessage(_) => EwsError::new("ErrorMimeContentInvalid"),
            // Lab: a message with an attachment over the send limit.
            SubmitError::MessageTooLarge => EwsError::msg("ErrorMessageSizeExceeded", "The message exceeds the maximum supported size., Cannot save changes made to an item to store."),
            SubmitError::Temporary(_) => EwsError::new("ErrorInternalServerError"),
        }
    })
}

/// A MIME message that is over what the mailbox may hold at all fails in the import, before the submission.
pub async fn check_imported_size(ctx: &Ctx, raw: &[u8]) -> R<()> {
    let own = ctx.snapshot().await?.mailbox_limits(ctx.caller.id);
    let sizes = ex_directory::mailboxlimits::MessageSizes::load(ctx.store(), own).await?;
    if ex_smtp::store_size(raw) as u64 > sizes.message() {
        return Err(EwsError::new("ErrorMimeContentInvalid"));
    }
    Ok(())
}

/// A new message needs the mailbox to be under its ProhibitSendReceive limit (`Quota.CheckForOverQuota(StorageShutoff)`
/// on create): `ErrorQuotaExceeded` otherwise.
pub async fn check_write_quota(ctx: &Ctx) -> R<()> {
    Ok(ctx.store().check_receive_quota(ctx.aid(), 0).await?)
}

/// Submitting needs the mailbox to be under its ProhibitSend limit (`Quota.Enforce(StorageOverQuotaLimit)`).
pub async fn check_send_quota(ctx: &Ctx) -> R<()> {
    Ok(ctx.store().check_send_quota(ctx.aid()).await?)
}

/// `PidTagOriginatorDeliveryReportRequested` (PT_BOOLEAN): Exchange creates it with every message a client writes
/// (`MessageItem.Create`: `IsDeliveryReceiptRequested = false`); a message delivered over SMTP or imported from MIME has
/// none unless it carried `Return-Receipt-To`, and EWS then omits `IsDeliveryReceiptRequested` (lab, OWA MailListItem).
/// The value is the delivery receipt request (`IsDeliveryReceiptRequested`).
pub const ORIGINATOR_DELIVERY_REPORT: u32 = 0x0023_000B;

/// Gives a message written through EWS the delivery-report property with its requested value.
pub async fn mark_originated(ctx: &Ctx, item_id: i64, requested: bool) {
    let _ = ctx.store().set_item_overlay(ctx.aid(), item_id, &[ex_store::PropBlob { tag: ORIGINATOR_DELIVERY_REPORT, value: vec![u8::from(requested)] }], &[]).await;
}

/// A held mailbox keeps a message sent without a copy ([`ex_store::Store::keep_sent_without_copy`]). The message has
/// gone out, so a failure is logged and not reported to the client.
pub async fn keep_unsaved(ctx: &Ctx, sent: &[u8]) -> Option<ex_store::Item> {
    let own = ctx.own();
    match own.store().keep_sent_without_copy(own.aid(), sent).await {
        Ok(Some(kept)) => Some(kept),
        Ok(None) => {
            if let Err(e) = own.store().log_unsaved_send(own.aid()).await {
                tracing::warn!(error = %e, "the events of a sent message were not written");
            }
            None
        }
        Err(e) => {
            tracing::warn!(error = %e, "a sent message of a held mailbox was not kept");
            None
        }
    }
}

/// Whether the message asks for a delivery receipt: Exchange's MIME conversion (`InboundMimeHeadersParser
/// .PromoteReturnReceiptTo` on reception, `ItemToMimeConverter.WriteReceiptHeaders` on sending) represents
/// `PidTagOriginatorDeliveryReportRequested` as `Return-Receipt-To`.
pub fn requests_delivery_receipt(raw: &[u8]) -> bool {
    mime::header_value(raw, "Return-Receipt-To").is_some()
}

/// Saves the sent copy (with Bcc) into `folder_id`, or Sent Items.
pub async fn save_copy(ctx: &Ctx, raw: &[u8], folder_id: Option<i64>) -> R<Item> {
    check_write_quota(ctx).await?;
    let fid = match folder_id {
        Some(f) => f,
        None => ctx.store().folder_by_role(ctx.aid(), FolderRole::SentItems).await?.id,
    };
    let item = ctx.store().append_message(ctx.aid(), fid, raw, Flags::SEEN, &[], None).await?;
    mark_originated(ctx, item.id, requests_delivery_receipt(raw)).await;
    Ok(item)
}

/// The deferred send time (`PidTagDeferredSendTime`, 0x3FEF) of the extended properties a CreateItem sets, when it is
/// still ahead of `now`.
pub fn deferred_in(changes: &[crate::extprops::Change], now: chrono::DateTime<chrono::Utc>) -> Option<chrono::DateTime<chrono::Utc>> {
    changes.iter().find_map(|c| match c {
        crate::extprops::Change::Set(uri, ex_rules::props::PropValue::SysTime(ft)) if uri.tag_id() == Some(0x3FEF) => crate::extprops::time_of(*ft).filter(|t| *t > now),
        _ => None,
    })
}

/// A message to submit that carries a deferred send time ahead of now stays in the Outbox until then. Returns whether the message is held. The copy for Sent Items
/// (`save`, `folder`) and the answered mark of the original are applied when it goes out.
pub async fn hold_if_deferred(ctx: &Ctx, item: &Item, save: bool, folder: Option<i64>) -> R<bool> {
    let overlay = ctx.store().item_overlay(ctx.aid(), item.id).await.unwrap_or_default();
    let Some(t) = ex_smtp::deferred::pending_at(&overlay, chrono::Utc::now()) else { return Ok(false) };
    check_send_quota(ctx).await?;
    let answers = crate::ops::respond::take_status(ctx, item).await;
    let envelope = ex_smtp::deferred::Envelope { recipients: Vec::new(), save, folder, answers };
    ex_smtp::deferred::hold(&ctx.state, ctx.aid(), item.id, t, &envelope).await?;
    Ok(true)
}
