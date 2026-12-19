//! `ConvertAttachmentToInline` of OWA's service (not an EWS operation): marks an attachment of a message as inline.
//!
//! Opens the root item for write,
//! loads the attachment, gives it a new GUID `ContentId` when it has none, sets `IsInline`, saves the attachment and the item.

use super::attach::resolve_attachment;
use crate::{
    Ctx, access,
    error::{EwsError, R},
    mime, props,
};

/// How the command ends, as `ConvertAttachmentToInlineInternal` sorts its exceptions.
pub enum Outcome {
    /// The attachment's `ContentId`.
    Converted(String),
    /// The `catch` clauses for `ErrorInvalidStoreIdException`, `ErrorCannotOpenFileAttachmentException` and
    /// `ObjectNotFoundException`: the response carries `ErrorMessage` and no `ContentId`.
    Failed(String),
    /// `InvalidIdMalformedException`: `OwaInvalidRequestException` (a fault of the whole call).
    Malformed(String),
    /// Any other failure propagates (access denied, a corrupt item): `(ResponseCode, message)`.
    Fault(String, String),
}

pub(crate) async fn convert(ctx: &Ctx, attachment_id: &str) -> Outcome {
    match run(ctx, attachment_id).await {
        Ok(cid) => Outcome::Converted(cid),
        // `AttachmentIdType` does not override `ToString`: the messages interpolate its type name.
        Err(e) if e.code == "ErrorInvalidIdMalformed" => Outcome::Malformed("Malformed ID: Microsoft.Exchange.Services.Core.Types.AttachmentIdType, ".to_owned()),
        Err(e) if matches!(e.code, "ErrorItemNotFound" | "ErrorInvalidAttachmentId" | "ErrorInvalidStoreId" | "ErrorCannotOpenFileAttachment") => Outcome::Failed(format!(
            "Exception encountered in ConvertAttachmentToInlineInternal. AttachmentId: Microsoft.Exchange.Services.Core.Types.AttachmentIdType {}: {}",
            e.code, e.message
        )),
        Err(e) => Outcome::Fault(e.code.to_owned(), e.message),
    }
}

async fn run(ctx: &Ctx, attachment_id: &str) -> R<String> {
    let (ctx, item, idx) = resolve_attachment(ctx, attachment_id, access::need::EDIT).await?;
    let ctx = &ctx;
    let new_cid = || uuid::Uuid::new_v4().to_string();
    if item.blob.is_none() {
        // Calendar items, contacts and tasks keep their attachments in the props.
        let mut atts = props::pim_attachments(&item.item_class, &item.props);
        let (a, _) = atts.get_mut(idx).ok_or_else(|| EwsError::new("ErrorInvalidAttachmentId"))?;
        let cid = a.content_id.clone().filter(|c| !c.is_empty()).unwrap_or_else(new_cid);
        a.content_id = Some(cid.clone());
        a.inline = true;
        let p = props::set_pim_attachments(&item.item_class, &item.props, &atts);
        ctx.store().update_props(ctx.aid(), item.id, &item.subject, &p).await?;
        return Ok(cid);
    }
    let raw = ctx.store().item_content(&item).await.map_err(|_| EwsError::new("ErrorItemCorrupt"))?;
    let mut doc = mime::parse_opened(&raw, &item.item_class, true, ctx.opens_signed());
    let a = doc.attachments.get_mut(idx).ok_or_else(|| EwsError::new("ErrorInvalidAttachmentId"))?;
    let cid = a.content_id.clone().filter(|c| !c.is_empty()).unwrap_or_else(new_cid);
    a.content_id = Some(cid.clone());
    a.inline = true;
    if doc.outer.is_some() {
        return Ok(cid);
    }
    super::items::replace_content(ctx, &item, &mime::build(&doc, true), item.flags, &item.keywords).await?;
    Ok(cid)
}
