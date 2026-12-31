//! Item operations: GetItem, CreateItem, UpdateItem, DeleteItem, MoveItem, CopyItem, SendItem.

use super::{close, message, open, require, typed_children};
use crate::{
    Ctx, access,
    error::{EwsError, R},
    ids,
    mime::{self, Att, MimeDoc, Person},
    props, render,
    render::{ItemKind, Shape, resolve_folder, resolve_item_id},
    send,
    xml::{NS_T, Node, Out},
};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use access::need;
use ex_store::followup::{COMPLETE, FLAGGED, FollowUp, NOT_FLAGGED};
use ex_store::{Flags, Folder, FolderRole, Item, NewItem};
use chrono::{DateTime, Utc};
use serde_json::json;

/// Largest message accepted through EWS.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let clean: String = s.split_whitespace().collect();
    B64.decode(clean).ok()
}

/// `<m:Items><t:Message><t:ItemId/></t:Message></m:Items>` for a stored item.
pub fn item_ref_xml(ctx: &Ctx, it: &Item) -> String {
    let mut o = Out::new();
    o.start("m:Items", &[]);
    let el = format!("t:{}", render::element_name(render::kind_of(&it.item_class), &it.item_class));
    o.start(&el, &[]);
    render::write_item_id(ctx, &mut o, "t:ItemId", it);
    o.end(&el);
    o.end("m:Items");
    o.finish()
}

fn sent_property_error(uri: &str) -> EwsError {
    let mut e = EwsError::new("ErrorInvalidPropertyUpdateSentMessage");
    let mut o = Out::new();
    o.empty("t:FieldURI", &[("FieldURI", uri)]);
    e.message_xml = Some(o.finish());
    e
}

fn item_id_nodes(req: &Node) -> R<Vec<&Node>> {
    // Lab: a request without ItemIds is an ErrorInvalidOperation fault with the id-parsing text.
    Ok(typed_children(Some(req.m("ItemIds").ok_or_else(|| EwsError::msg("ErrorInvalidOperation", "Id is malformed."))?)))
}

/// Resolves ItemId / OccurrenceItemId / RecurringMasterItemId (an occurrence resolves to its series master).
/// The caller needs `need` rights on the item's folder.
pub(super) async fn resolve_any(ctx: &Ctx, n: &Node, need: u32) -> R<(Ctx, Item, Folder)> {
    match n.name.as_str() {
        "ItemId" => resolve_item_id(ctx, n.attr("Id").unwrap_or_default(), n.attr("ChangeKey"), need).await,
        "OccurrenceItemId" => resolve_item_id(ctx, n.attr("RecurringMasterId").unwrap_or_default(), n.attr("ChangeKey"), need).await,
        "RecurringMasterItemId" => resolve_item_id(ctx, n.attr("OccurrenceId").unwrap_or_default(), n.attr("ChangeKey"), need).await,
        _ => Err(EwsError::new("ErrorInvalidIdMalformed")),
    }
}

/// Which occurrence of a series an id names: the original start an occurrence `ItemId` carries, or the
/// 1-based `InstanceIndex` of an `OccurrenceItemId`. `None` for ids of whole items.
fn occurrence_selector(n: &Node) -> R<Option<(Option<i64>, Option<usize>)>> {
    match n.name.as_str() {
        "OccurrenceItemId" => {
            let index = n.attr("InstanceIndex").and_then(|i| i.trim().parse::<usize>().ok()).ok_or_else(|| EwsError::new("ErrorInvalidIdMalformed"))?;
            Ok(Some((None, Some(index))))
        }
        "ItemId" => Ok(ids::decode(n.attr("Id").unwrap_or_default())?.occurrence.map(|t| (Some(t), None))),
        _ => Ok(None),
    }
}

/// The occurrence an id names (see [`occurrence_selector`]) of the series `it`.
fn occurrence_of(it: &Item, sel: (Option<i64>, Option<usize>)) -> R<Item> {
    props::find_occurrence(it, sel.0, sel.1).map_err(|code| match code {
        // Lab: the text of a missing (deleted) occurrence.
        "ErrorItemNotFound" => EwsError::msg(code, "The occurrence couldn't be found., Item not found."),
        _ => EwsError::new(code),
    })
}

/// Whether a GetItem shape asks for a named property the mailbox has no id for: the read of a missing item then fails
/// while the names are looked up, before any property is read, which gives another text.
// Lab: always so
// for the Default and AllProperties shapes, which name properties a mailbox never gets; for an extended property only
// until the mailbox has the name.
async fn asks_unmapped_property(ctx: &Ctx, n: &Node, shape: &Shape) -> bool {
    if shape.base != render::Base::IdOnly {
        return true;
    }
    let id = ["Id", "RecurringMasterId", "OccurrenceId"].iter().find_map(|a| n.attr(a)).unwrap_or_default();
    let Ok(d) = ids::decode_item(id) else { return false };
    let Ok(ctx) = access::mailbox_by_guid(ctx, &d.guid).await else { return false };
    for p in &shape.ext {
        if let Ok(uri) = &p.uri
            && crate::extprops::property_id(&ctx, uri, false).await.is_none()
        {
            return true;
        }
    }
    false
}

/// Whether a DeleteItem request is handled as a batch, in which an item that is gone counts as deleted: two or more
/// items of one mailbox, each with a ChangeKey that names a type other than calendar item or task.
fn is_batch_delete(ctx: &Ctx, nodes: &[&Node]) -> bool {
    if ctx.ver <= crate::Ver::EXCHANGE2007 || nodes.len() < 2 {
        return false;
    }
    let mut mailbox = None;
    nodes.iter().all(|n| {
        let Ok(d) = ids::decode_item(n.attr("Id").unwrap_or_default()) else { return false };
        n.name == "ItemId" && d.occurrence.is_none() && *mailbox.get_or_insert(d.guid) == d.guid && n.attr("ChangeKey").is_some_and(ids::can_be_bulk_deleted)
    })
}

pub async fn get_item(ctx: &Ctx, req: &Node) -> R<String> {
    let shape = Shape::parse(req.m("ItemShape"), false)?;
    let mut o = Out::new();
    open(&mut o, "GetItem");
    for n in item_id_nodes(req)? {
        let r: R<String> = async {
            let (ctx, mut it, _) = match resolve_any(ctx, n, need::READ).await {
                Err(e) if e.code == "ErrorItemNotFound" && asks_unmapped_property(ctx, n, &shape).await => {
                    return Err(EwsError::msg(e.code, "The specified object was not found in the store., Cannot get ID from name."));
                }
                r => r?,
            };
            if let Some(sel) = occurrence_selector(n)? {
                it = occurrence_of(&it, sel)?;
            }
            let mut x = Out::new();
            x.start("m:Items", &[]);
            render::write_item(&ctx, &mut x, &it, &shape).await?;
            x.end("m:Items");
            Ok(x.finish())
        }
        .await;
        message(&mut o, "GetItemResponseMessage", r);
    }
    close(&mut o, "GetItem");
    Ok(o.finish())
}

// ------------------------------------------------------------------ CreateItem

fn categories_of(n: &Node) -> Vec<String> {
    n.all(NS_T, "String").map(|s| s.trimmed().to_owned()).filter(|s| !s.is_empty()).collect()
}

/// Values carried by extended properties: `PidTagMessageFlags` (0x0E07), `PidTagFlagStatus` (0x1090) and
/// `PidTagMessageDeliveryTime` (0x0E06).
#[derive(Default)]
struct ExtFlags {
    message_flags: Option<i64>,
    flag_status: Option<i64>,
    delivery_time: Option<chrono::DateTime<chrono::Utc>>,
}

fn ext_flags(container: &Node) -> ExtFlags {
    let mut e = ExtFlags::default();
    for p in container.all(NS_T, "ExtendedProperty") {
        let tag = p
            .t("ExtendedFieldURI")
            .and_then(|u| u.attr("PropertyTag"))
            .and_then(|t| u32::from_str_radix(t.trim_start_matches("0x").trim_start_matches("0X"), 16).ok());
        let text = p.t_text("Value").map(str::to_owned);
        let val = text.as_deref().and_then(|v| v.parse::<i64>().ok());
        match (tag, val) {
            (Some(0x0E07), Some(v)) => e.message_flags = Some(v),
            (Some(0x1090), Some(v)) => e.flag_status = Some(v),
            _ => {}
        }
        if tag == Some(0x0E06)
            && let Some(t) = text.as_deref().and_then(|v| chrono::DateTime::parse_from_rfc3339(v.trim()).ok())
        {
            e.delivery_time = Some(t.with_timezone(&chrono::Utc));
        }
    }
    e
}

struct NewMessage {
    raw: Vec<u8>,
    keywords: Vec<String>,
    is_read: Option<bool>,
    ext: ExtFlags,
    /// `IsDeliveryReceiptRequested`: `PidTagOriginatorDeliveryReportRequested`, written with the item (see `send::mark_originated`).
    delivery_receipt: bool,
    /// `Flag/FlagStatus` is `Flagged`: the message is saved with a follow-up flag, whose subject is the message
    /// subject (Exchange's EWS item schema stores `ItemSchema.FlagSubject` with the item).
    flag_subject: Option<String>,
    /// The follow-up flag the item is created with (`Flag`: `Flagged` / `Complete` with its dates).
    follow_up: Option<FollowUp>,
}

fn parse_attachment(a: &Node) -> R<Option<Att>> {
    if a.name != "FileAttachment" {
        // TODO(live): ItemAttachment / ReferenceAttachment.
        return Ok(None);
    }
    let data = match a.t("Content") {
        Some(c) => b64_decode(c.trimmed()).ok_or_else(|| EwsError::msg("ErrorInvalidRequest", "The attachment content is not valid base64."))?,
        None => Vec::new(),
    };
    Ok(Some(Att {
        name: a.t_text("Name").unwrap_or("attachment").to_owned(),
        content_type: a.t_text("ContentType").unwrap_or("application/octet-stream").to_owned(),
        content_id: a.t_text("ContentId").map(str::to_owned).filter(|s| !s.is_empty()),
        content_location: a.t_text("ContentLocation").map(str::to_owned).filter(|s| !s.is_empty()),
        inline: a.t_text("IsInline").and_then(crate::xml::parse_bool).unwrap_or(false),
        size: data.len(),
        data,
        pim_id: String::new(),
    }))
}

fn person_of(n: &Node) -> Option<Person> {
    render::parse_recipients(n).into_iter().next()
}

fn apply_body(doc: &mut MimeDoc, b: &Node) {
    let text = b.trimmed_text();
    if b.attr("BodyType") == Some("HTML") {
        doc.html = Some(text);
    } else {
        doc.text = Some(text);
    }
}

trait BodyText {
    fn trimmed_text(&self) -> String;
}
impl BodyText for Node {
    /// Body text is significant: keep inner whitespace, drop only a single trailing newline pair from pretty printing.
    fn trimmed_text(&self) -> String {
        self.text.clone()
    }
}

fn new_message(ctx: &Ctx, m: &Node, sending: bool) -> R<NewMessage> {
    let keywords = m.t("Categories").map(categories_of).unwrap_or_default();
    let is_read = m.t_text("IsRead").and_then(crate::xml::parse_bool);
    let ext = ext_flags(m);
    let follow_up = m.t("Flag").and_then(|f| parse_flag(f, &ctx.tz.zone())).filter(|f| *f != FollowUp::Clear);
    let flag_subject = matches!(follow_up, Some(FollowUp::Flagged { .. })).then(|| m.t_text("Subject").unwrap_or_default().to_owned());
    let (raw, delivery_receipt) = if let Some(mc) = m.t("MimeContent") {
        let raw = b64_decode(mc.trimmed()).ok_or_else(|| EwsError::new("ErrorMimeContentInvalidBase64String"))?;
        if raw.len() > MAX_MESSAGE {
            return Err(EwsError::new("ErrorMessageSizeExceeded"));
        }
        if mail_parser::MessageParser::default().parse_headers(&raw).is_none() {
            return Err(EwsError::new("ErrorMimeContentInvalid"));
        }
        let raw = send::prepare(&raw);
        let delivery = send::requests_delivery_receipt(&raw);
        (raw, delivery)
    } else {
        let mut d = MimeDoc { subject: m.t_text("Subject").unwrap_or_default().to_owned(), ..Default::default() };
        let mut delivery_receipt = false;
        for c in m.children.iter().filter(|c| c.ns == NS_T) {
            match c.name.as_str() {
                "Body" => apply_body(&mut d, c),
                "Importance" => d.importance = Some(c.trimmed().to_owned()),
                "Sensitivity" => d.sensitivity = Some(c.trimmed().to_owned()),
                "ToRecipients" => d.to = render::parse_recipients(c),
                "CcRecipients" => d.cc = render::parse_recipients(c),
                "BccRecipients" => d.bcc = render::parse_recipients(c),
                "ReplyTo" => d.reply_to = render::parse_recipients(c),
                "From" => d.from = person_of(c),
                "Sender" => d.sender = person_of(c),
                "InReplyTo" => d.in_reply_to = Some(c.trimmed().to_owned()),
                "References" => d.references = Some(c.trimmed().to_owned()),
                "InternetMessageId" => d.message_id = Some(c.trimmed().to_owned()),
                "IsReadReceiptRequested" if c.trimmed() == "true" => {
                    d.read_receipt_to = Some(format!("<{}>", ctx.caller.primary_address));
                }
                "IsDeliveryReceiptRequested" => {
                    delivery_receipt = c.trimmed() == "true";
                    d.delivery_receipt_to = delivery_receipt.then(|| format!("<{}>", ctx.caller.primary_address));
                }
                "InternetMessageHeaders" => {
                    for h in c.all(NS_T, "InternetMessageHeader") {
                        if let Some(k) = h.attr("HeaderName") {
                            d.extra_headers.push((k.to_owned(), h.trimmed().to_owned()));
                        }
                    }
                }
                "Attachments" => {
                    for a in &c.children {
                        if let Some(att) = parse_attachment(a)? {
                            d.attachments.push(att);
                        }
                    }
                }
                _ => {}
            }
        }
        // Lab: a message saved with SaveOnly carries no From or Sender; the submission adds them.
        if d.from.is_none() && sending {
            d.from = Some(Person { name: ctx.caller.display_name.clone(), email: ctx.caller.primary_address.clone() });
        }
        if d.text.is_none() && d.html.is_none() {
            d.text = Some(String::new());
        }
        d.message_id.get_or_insert_with(|| format!("{}@{}", uuid::Uuid::new_v4(), ctx.state.config.hostname));
        d.date.get_or_insert_with(|| chrono::Utc::now().timestamp());
        // Lab: one attachment `smime.p7m` on a message of an S/MIME class is the message's content.
        d.smime = m.t_text("ItemClass").filter(|c| ex_mapi::smime::is_smime(c.trim())).map(|_| String::new());
        (mime::build(&d, true), delivery_receipt)
    };
    Ok(NewMessage { raw, keywords, is_read, ext, delivery_receipt, flag_subject, follow_up })
}

fn flags_for_new(_folder: &Folder, nm: &NewMessage) -> Flags {
    // A message created through EWS and saved is a draft (MSGFLAG_UNSENT) that is marked read, in any folder
    // (lab: IsDraft true and IsRead true for CreateItem SaveOnly into a custom folder).
    let mut f = Flags(0).with(Flags::DRAFT).with(Flags::SEEN);
    match nm.is_read {
        Some(true) => f = f.with(Flags::SEEN),
        Some(false) => f = f.without(Flags::SEEN),
        None => {}
    }
    if let Some(m) = nm.ext.message_flags {
        f = if m & 1 != 0 { f.with(Flags::SEEN) } else { f.without(Flags::SEEN) };
        f = if m & 8 != 0 { f.with(Flags::DRAFT) } else { f.without(Flags::DRAFT) };
    }
    if let Some(st) = nm.ext.flag_status {
        f = f.with_follow_up(st as i32);
    }
    match nm.follow_up {
        Some(FollowUp::Flagged { .. }) => f = f.with_follow_up(FLAGGED),
        Some(FollowUp::Complete { .. }) => f = f.with_follow_up(COMPLETE),
        _ => {}
    }
    f
}

/// `Flag` (`FlagType`): `FlagStatus` with `StartDate`, `DueDate` and `CompleteDate`.
pub(super) fn parse_flag(f: &Node, zone: &ex_cal::Zone) -> Option<FollowUp> {
    let date = |name: &str| f.t_text(name).and_then(|t| parse_flag_date(t, zone));
    match f.t_text("FlagStatus")?.trim() {
        "Flagged" => Some(FollowUp::Flagged { start: date("StartDate"), due: date("DueDate") }),
        "Complete" => Some(FollowUp::Complete { time: date("CompleteDate") }),
        "NotFlagged" => Some(FollowUp::Clear),
        _ => None,
    }
}

/// A flag date without an offset is a wall-clock time of the request's zone (lab).
fn parse_flag_date(t: &str, zone: &ex_cal::Zone) -> Option<DateTime<Utc>> {
    let t = t.trim();
    DateTime::parse_from_rfc3339(t)
        .map(|d| d.with_timezone(&Utc))
        .ok()
        .or_else(|| chrono::NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S%.f").ok().map(|n| zone.local_to_utc(n)))
}

pub async fn create_item(ctx: &Ctx, req: &Node) -> R<String> {
    let disposition = req.attr("MessageDisposition");
    let saved = req.m("SavedItemFolderId").and_then(|s| s.children.first());
    // Lab: a CreateItem without Items answers "Id must be non-empty." (ErrorInvalidRequest fault).
    let items = typed_children(Some(req.m("Items").ok_or_else(|| EwsError::msg("ErrorInvalidRequest", "Id must be non-empty."))?));
    let mut o = Out::new();
    open(&mut o, "CreateItem");
    // Whether nothing is sent: the request is then one save of the item. What is sent is changed again, as on the lab.
    let invites = req.attr("SendMeetingInvitations").is_some_and(|v| v != "SendToNone");
    for n in items {
        let saves_only = !invites && matches!(n.name.as_str(), "Message" | "CalendarItem" | "Contact" | "Task" | "DistributionList" | "ReplyToItem" | "ReplyAllToItem" | "ForwardItem") && disposition.is_none_or(|d| d == "SaveOnly");
        let create = Box::pin(async {
            match n.name.as_str() {
                "Message" => {
                    // Lab: a MessageDisposition outside the enumeration acts as SendOnly (it sends and keeps no copy).
                    let disp = match disposition {
                        None => "SaveOnly",
                        Some(d @ ("SaveOnly" | "SendOnly" | "SendAndSaveCopy")) => d,
                        Some(_) => "SendOnly",
                    };
                    let nm = new_message(ctx, n, disp != "SaveOnly")?;
                    if disp != "SaveOnly" && n.t("MimeContent").is_some() {
                        send::check_imported_size(ctx, &nm.raw).await?;
                    }
                    // The ExtendedProperty children of the item are set on the saved object
                    // (`ExtendedPropertyProperty.Set`, `CreateItem` property update list).
                    let ext_changes = crate::extprops::changes_of_container(n)?;
                    // `item:PolicyTag` of a new item (`ItemPolicyTagProperty.Set`). Exchange stores no period for a tag that
                    // deletes nothing here (`SetPolicyTagForDeleteOnNewItem`), and the folder's or default tag would then take
                    // the item over; exmail stamps it like an existing item, so that "never delete" holds.
                    let policy_tag = match n.t("PolicyTag") {
                        Some(t) => super::retention_tag::explicit_tag(t)?,
                        None => None,
                    };
                    let archive_tag = match n.t("ArchiveTag") {
                        Some(t) => super::retention_tag::explicit_tag(t)?,
                        None => None,
                    };
                    match disp {
                        "SaveOnly" => {
                            let (tctx, folder) = match saved {
                                Some(s) => resolve_folder(ctx, s, need::CREATE).await?,
                                None => {
                                    let own = ctx.own();
                                    let f = own.store().folder_by_role(own.aid(), FolderRole::Drafts).await?;
                                    (own, f)
                                }
                            };
                            send::check_write_quota(&tctx).await?;
                            if let Some(tag) = policy_tag {
                                super::retention_tag::check(tctx.store(), tctx.aid(), tag).await?;
                            }
                            if let Some(tag) = archive_tag {
                                super::retention_tag::check_archive(tctx.store(), tctx.aid(), tag).await?;
                            }
                            let mut item = tctx.store().append_message(tctx.aid(), folder.id, &nm.raw, flags_for_new(&folder, &nm), &nm.keywords, nm.ext.delivery_time).await?;
                            // Lab: a message imported from MIME carries no delivery-report property, one written as item XML does.
                            if n.t("MimeContent").is_none() {
                                Box::pin(send::mark_originated(&tctx, item.id, nm.delivery_receipt)).await;
                                // Lab: a message made from properties keeps no transport headers, so its stored size is
                                // that of the properties, not of the MIME exmail generates for it.
                                let _ = tctx.store().set_message_base(tctx.aid(), item.id, ex_store::msgsize::property_base(&nm.raw, &item.item_class)).await;
                            }
                            if let Some(updated) = crate::extprops::apply_item(&tctx, item.id, &ext_changes).await? {
                                item = updated;
                            }
                            // The message item schema stores FlagSubject with a flagged item; ActiveSync
                            // reports it in `Email:Flag` (XsoFlagProperty.LoadFlagData).
                            if let Some(subject) = &nm.flag_subject {
                                let props = serde_json::json!({ "flagSubject": subject });
                                item = tctx.store().update_props(tctx.aid(), item.id, &item.subject, &props).await?;
                            }
                            // The flag's dates and the properties Exchange writes for it (`Item.SetFlag` / `CompleteFlag`).
                            if let Some(f) = &nm.follow_up {
                                item = tctx.store().set_follow_up(tctx.aid(), item.id, f.clone()).await?;
                            }
                            if let Some(tag) = policy_tag {
                                ex_directory::mrm::assign_item_tag(tctx.store(), tctx.aid(), item.id, Some(tag)).await?;
                                item = tctx.store().item(tctx.aid(), item.id).await?;
                            }
                            if let Some(tag) = archive_tag {
                                ex_directory::mrm::assign_item_archive_tag(tctx.store(), tctx.aid(), item.id, Some(tag)).await?;
                                item = tctx.store().item(tctx.aid(), item.id).await?;
                            }
                            Ok(item_ref_xml(&tctx, &item))
                        }
                        "SendOnly" | "SendAndSaveCopy" => {
                            let dest = match saved {
                                Some(s) if disp == "SendAndSaveCopy" => Some(resolve_folder(ctx, s, need::CREATE).await?),
                                _ => None,
                            };
                            // A deferred send time (0x3FEF) ahead of now holds the message in the Outbox.
                            if let Some(t) = send::deferred_in(&ext_changes, chrono::Utc::now()) {
                                let own = ctx.own();
                                send::check_send_quota(&own).await?;
                                send::check_write_quota(&own).await?;
                                let outbox = own.store().folder_by_role(own.aid(), FolderRole::Outbox).await?;
                                let item = own.store().append_message(own.aid(), outbox.id, &nm.raw, Flags(0).with(Flags::SEEN), &nm.keywords, None).await?;
                                Box::pin(send::mark_originated(&own, item.id, nm.delivery_receipt)).await;
                                crate::extprops::apply_item(&own, item.id, &ext_changes).await?;
                                let folder = dest.as_ref().filter(|(c, _)| c.aid() == own.aid()).map(|(_, f)| f.id);
                                let envelope = ex_smtp::deferred::Envelope { recipients: Vec::new(), save: disp == "SendAndSaveCopy", folder, answers: None };
                                ex_smtp::deferred::hold(&own.state, own.aid(), item.id, t, &envelope).await?;
                                return Ok("<m:Items/>".to_owned());
                            }
                            if disp == "SendAndSaveCopy"
                                && let Some(tag) = policy_tag
                            {
                                let cctx = dest.as_ref().map_or_else(|| ctx.own(), |(c, _)| c.clone());
                                super::retention_tag::check(cctx.store(), cctx.aid(), tag).await?;
                            }
                            if disp == "SendAndSaveCopy"
                                && let Some(tag) = archive_tag
                            {
                                let cctx = dest.as_ref().map_or_else(|| ctx.own(), |(c, _)| c.clone());
                                super::retention_tag::check_archive(cctx.store(), cctx.aid(), tag).await?;
                            }
                            // The properties set on the item go with it (TNEF): a reply carrying `PidLidVerbResponse`
                            // and `PidTagReportTag` is a vote.
                            let sent = send::submit_with_vote(ctx, &nm.raw, send::vote_of_changes(&ext_changes)).await?;
                            if disp == "SendOnly" {
                                send::keep_unsaved(ctx, &sent).await;
                            }
                            if disp == "SendAndSaveCopy" {
                                // The copy goes to the saved-items folder (any mailbox the caller may write to), else
                                // to the caller's own Sent Items.
                                let (cctx, folder) = match dest {
                                    Some((c, f)) => (c, Some(f.id)),
                                    None => (ctx.own(), None),
                                };
                                let copy = send::save_copy(&cctx, &sent, folder).await?;
                                if !nm.keywords.is_empty() {
                                    cctx.store().set_flags(cctx.aid(), copy.id, copy.flags, Some(&nm.keywords)).await?;
                                }
                                if let Some(tag) = policy_tag {
                                    ex_directory::mrm::assign_item_tag(cctx.store(), cctx.aid(), copy.id, Some(tag)).await?;
                                }
                                if let Some(tag) = archive_tag {
                                    ex_directory::mrm::assign_item_archive_tag(cctx.store(), cctx.aid(), copy.id, Some(tag)).await?;
                                }
                            }
                            Ok("<m:Items/>".to_owned())
                        }
                        _ => Err(EwsError::msg("ErrorInvalidRequest", "MessageDisposition is invalid.")),
                    }
                }
                "AcceptItem" | "TentativelyAcceptItem" | "DeclineItem" => super::meeting::response_object(ctx, n, disposition).await,
                "ReplyToItem" | "ReplyAllToItem" | "ForwardItem" => super::respond::create(ctx, n, disposition, saved).await,
                "ApproveRequestItem" | "RejectRequestItem" | "VotingResponseItem" => super::approval::create(ctx, n, disposition, saved).await,
                "RemoveItem" => super::meeting::remove_item(ctx, n).await,
                "AcceptSharingInvitation" => super::sharing::accept_sharing_invitation(ctx, n).await,
                "CancelCalendarItem" => super::meeting::cancel_calendar_item(ctx, n, disposition).await,
                "ProposeNewTime" => Err(EwsError::new("ErrorInvalidOperation")),
                "DistributionList" => {
                    // A DistributionList is created in a contacts folder (`IPM.DistList`); `DisplayName` is its subject.
                    let (ctx, folder) = match saved {
                        Some(s) => resolve_folder(ctx, s, need::CREATE).await?,
                        None => {
                            let own = ctx.own();
                            let f = own.store().folder_by_role(own.aid(), FolderRole::Contacts).await?;
                            (own, f)
                        }
                    };
                    send::check_write_quota(&ctx).await?;
                    let name = n.t_text("DisplayName").map(|s| s.trim().to_owned()).unwrap_or_default();
                    let members = match n.t("Members") {
                        Some(m) => dl_members(&ctx, m)?,
                        None => Vec::new(),
                    };
                    let keywords = n.t("Categories").map(categories_of).unwrap_or_default();
                    let mut p = crate::distlist::to_props(None, &name, &members);
                    if !keywords.is_empty() {
                        p["categories"] = json!(keywords);
                    }
                    let ext_changes = crate::extprops::changes_of_container(n)?;
                    let item = ctx
                        .store()
                        .create_item(ctx.aid(), folder.id, NewItem { item_class: "IPM.DistList".into(), subject: name, props: p, flags: Flags(0), keywords })
                        .await?;
                    let mut item = ctx.store().item(ctx.aid(), item.id).await.unwrap_or(item);
                    if let Some(updated) = crate::extprops::apply_item(&ctx, item.id, &ext_changes).await? {
                        item = updated;
                    }
                    Ok(item_ref_xml(&ctx, &item))
                }
                "CalendarItem" | "Contact" | "Task" => {
                    let cal = n.name == "CalendarItem";
                    let send = if cal { Some(super::meeting::require_invitations(req)?) } else { None };
                    let task = n.name == "Task";
                    let (ctx, folder) = match saved {
                        Some(s) => resolve_folder(ctx, s, need::CREATE).await?,
                        None => {
                            let own = ctx.own();
                            let f = own.store().folder_by_role(own.aid(), if cal { FolderRole::Calendar } else if task { FolderRole::Tasks } else { FolderRole::Contacts }).await?;
                            (own, f)
                        }
                    };
                    send::check_write_quota(&ctx).await?;
                    let mut view = if cal { json!({"ReminderIsSet": true, "ReminderMinutesBeforeStart": 15}) } else { json!({}) };
                    let zone = ctx.tz.zone();
                    props::apply_element(&[if cal { props::CAL } else if task { props::TASK } else { props::CONTACT }, props::COMMON], n, &mut view, &zone);
                    if cal {
                        props::name_request_zone(n, &mut view, &zone);
                    }
                    if task {
                        check_percent_complete(&view)?;
                    }
                    let mut subject = n.t_text("Subject").unwrap_or_default().to_owned();
                    if !cal && !task {
                        props::autofill_contact(&mut view);
                        if subject.is_empty() {
                            subject = props::contact_display_name(&view, "");
                        }
                    }
                    let keywords = n.t("Categories").map(categories_of).unwrap_or_default();
                    let class = n.t_text("ItemClass").map(str::to_owned).unwrap_or_else(|| if cal { ex_pim::CLASS_APPOINTMENT } else if task { ex_pim::CLASS_TASK } else { ex_pim::CLASS_CONTACT }.to_owned());
                    let mut p = props::merge_view(&class, &json!({}), &view, &subject, &keywords, ctx.owa);
                    if let Some(atts) = n.t("Attachments") {
                        let mut files = Vec::new();
                        for a in &atts.children {
                            if let Some(att) = parse_attachment(a)? {
                                files.push((att, false));
                            }
                        }
                        if !files.is_empty() {
                            p = props::set_pim_attachments(&class, &p, &files);
                        }
                    }
                    let mut outbox = None;
                    if let Some(send) = send.filter(|_| matches!(props::pim_of(&class), props::Pim::Calendar)) {
                        let h = super::meeting::host(&ctx).await?;
                        let owner = super::meeting::owner(&h, &ctx)?;
                        let (c, out) = ex_assist::organizer::on_create(&owner, ex_pim::CalendarItem::from_props(&p), send).map_err(super::meeting::assist_error)?;
                        p = c.to_props();
                        outbox = Some((h, owner, out));
                    }
                    let ext_changes = crate::extprops::changes_of_container(n)?;
                    let item = ctx
                        .store()
                        .create_item(ctx.aid(), folder.id, NewItem { item_class: class, subject, props: p, flags: Flags(0), keywords })
                        .await?;
                    // The messages go out once the meeting is stored: a room answers within the call.
                    if let Some((h, owner, out)) = outbox {
                        out.send(&h, &owner, ctx.caller.id).await.map_err(super::meeting::assist_error)?;
                    }
                    let mut item = ctx.store().item(ctx.aid(), item.id).await.unwrap_or(item);
                    if let Some(updated) = crate::extprops::apply_item(&ctx, item.id, &ext_changes).await? {
                        item = updated;
                    }
                    Ok(item_ref_xml(&ctx, &item))
                }
                other => Err(EwsError::msg("ErrorInvalidOperation", format!("Creating {other} items is not supported."))),
            }
        });
        let r: R<String> = if saves_only { ex_store::events::one_save(create).await } else { create.await };
        message(&mut o, "CreateItemResponseMessage", r);
    }
    close(&mut o, "CreateItem");
    Ok(o.finish())
}

// ------------------------------------------------------------------ content replacement

/// Replaces the MIME of a message in place (the item keeps its id and UID) and applies flags and keywords.
pub async fn replace_content(ctx: &Ctx, item: &Item, raw: &[u8], flags: Flags, keywords: &[String]) -> R<Item> {
    let new = ctx.store().replace_message_content(ctx.aid(), item.id, raw).await?;
    // Lab: a message that never went through the transport keeps the stored size of its properties after a change.
    if crate::mime::header_value(raw, "Received").is_none() {
        let _ = ctx.store().set_message_base(ctx.aid(), item.id, ex_store::msgsize::property_base(raw, &item.item_class)).await;
    }
    if new.flags != flags || new.keywords != keywords {
        return Ok(ctx.store().set_flags(ctx.aid(), item.id, flags, Some(keywords)).await?);
    }
    Ok(new)
}

// ------------------------------------------------------------------ UpdateItem

fn field_name(u: &Node) -> Option<(String, bool)> {
    // (local field name or "0xTAG" for extended, is_extended)
    for c in &u.children {
        match c.name.as_str() {
            "FieldURI" | "IndexedFieldURI" => {
                return c.attr("FieldURI").map(|f| (f.split_once(':').map_or(f, |x| x.1).to_owned(), false));
            }
            "ExtendedFieldURI" => return c.attr("PropertyTag").map(|t| (t.to_ascii_lowercase(), true)),
            _ => {}
        }
    }
    None
}

fn container_of(u: &Node) -> Option<&Node> {
    u.children.iter().find(|c| !matches!(c.name.as_str(), "FieldURI" | "IndexedFieldURI" | "ExtendedFieldURI"))
}

pub async fn update_item(ctx: &Ctx, req: &Node) -> R<String> {
    let resolution = req.attr("ConflictResolution").unwrap_or("AutoResolve");
    let disposition = req.attr("MessageDisposition");
    let saved = req.m("SavedItemFolderId").and_then(|s| s.children.first());
    let changes = typed_children(Some(require(req.m("ItemChanges"), "ItemChanges")?));
    let mut o = Out::new();
    open(&mut o, "UpdateItem");
    for ch in changes {
        let r: R<String> = async {
            let idn = ch.children.iter().find(|c| matches!(c.name.as_str(), "ItemId" | "OccurrenceItemId" | "RecurringMasterItemId")).ok_or_else(|| EwsError::new("ErrorInvalidIdMalformed"))?;
            let (ctx, mut item, _) = resolve_any(ctx, idn, need::EDIT).await?;
            let ctx = &ctx;
            // `item` is the occurrence meanwhile.
            let mut series: Option<Item> = None;
            if render::kind_of(&item.item_class) == ItemKind::Calendar
                && let Some(sel) = occurrence_selector(idn)?
            {
                let occ = occurrence_of(&item, sel)?;
                series = Some(std::mem::replace(&mut item, occ));
            }
            // Lab: every ConflictResolution but AlwaysOverwrite needs the ChangeKey of the id.
            if resolution != "AlwaysOverwrite" && idn.attr("ChangeKey").is_none() {
                return Err(EwsError::msg("ErrorChangeKeyRequiredForWriteOperations", "ChangeKey is required for this operation."));
            }
            if resolution == "NeverOverwrite"
                && let Some(ck) = idn.attr("ChangeKey")
            {
                let m = ids::parse_change_key(ck, &ctx.ids.guid)?;
                if m >= 0 && m != item.modseq {
                    return Err(EwsError::msg("ErrorIrresolvableConflict", "The send or update operation could not be performed because the change key passed in the request does not match the current change key for the item."));
                }
            }
            let kind = render::kind_of(&item.item_class);
            let send = if kind == ItemKind::Calendar { Some(super::meeting::require_updates(req)?) } else { None };
            let mut flags = item.flags;
            // The follow-up flag an update sets, with its dates.
            let mut follow_up: Option<FollowUp> = None;
            let mut keywords = item.keywords.clone();
            let mut subject = item.subject.clone();
            let mut p = props::view(&item);
            // A distribution list's name and members (stored format: `distlist`).
            let is_dl = render::is_distlist(&item.item_class);
            let mut dl: Option<(String, Vec<crate::distlist::Member>)> = None;
            let mut doc: Option<MimeDoc> = None;
            let mut doc_dirty = false;
            let mut props_dirty = false;
            // `PidTagOriginatorDeliveryReportRequested` written by the update: `Some(Some(v))` sets, `Some(None)` deletes.
            let mut origin_change: Option<Option<bool>> = None;
            let mut ext_changes = Vec::new();
            // `item:PolicyTag`: `Some(Some(tag))` sets, `Some(None)` clears ("use folder policy").
            let mut policy_tag = None;
            // `item:ArchiveTag`, the same way.
            let mut archive_tag = None;
            for u in typed_children(ch.t("Updates")) {
                crate::propcheck::check_item_update(&item.item_class, u)?;
                if field_name(u).is_some_and(|(n, ext)| !ext && n == "PolicyTag") {
                    if u.name == "DeleteItemField" {
                        policy_tag = Some(None);
                    } else if let Some(t) = container_of(u).and_then(|c| c.t("PolicyTag"))
                        && let Some(tag) = super::retention_tag::explicit_tag(t)?
                    {
                        super::retention_tag::check(ctx.store(), ctx.aid(), tag).await?;
                        policy_tag = Some(Some(tag));
                    }
                }
                if field_name(u).is_some_and(|(n, ext)| !ext && n == "ArchiveTag") {
                    if u.name == "DeleteItemField" {
                        archive_tag = Some(None);
                    } else if let Some(t) = container_of(u).and_then(|c| c.t("ArchiveTag"))
                        && let Some(tag) = super::retention_tag::explicit_tag(t)?
                    {
                        super::retention_tag::check_archive(ctx.store(), ctx.aid(), tag).await?;
                        archive_tag = Some(Some(tag));
                    }
                }
                // ExtendedFieldURI updates go to the property overlay (`ExtendedPropertyProperty.SetUpdate` /
                // `DeleteUpdate`). Built-in tags (flags, size) are handled with the item's own fields below.
                if let Some(c) = crate::extprops::change_of_update(u)? {
                    ext_changes.push(c);
                }
            }
            // `ItemPolicyTagProperty` opens the item on its own and saves it.
            if let Some(tag) = policy_tag {
                ex_directory::mrm::assign_item_tag(ctx.store(), ctx.aid(), item.id, tag).await?;
                if series.is_none() {
                    item = ctx.store().item(ctx.aid(), item.id).await?;
                }
            }
            if let Some(tag) = archive_tag {
                ex_directory::mrm::assign_item_archive_tag(ctx.store(), ctx.aid(), item.id, tag).await?;
                if series.is_none() {
                    item = ctx.store().item(ctx.aid(), item.id).await?;
                }
            }
            let load = async |doc: &mut Option<MimeDoc>| -> R<()> {
                if doc.is_none() {
                    let raw = ctx.store().item_content(&item).await.map_err(|_| EwsError::new("ErrorItemCorrupt"))?;
                    *doc = Some(mime::parse_item(&raw, &item.item_class, true));
                }
                Ok(())
            };
            for u in typed_children(ch.t("Updates")) {
                let Some((name, ext)) = field_name(u) else { continue };
                let container = container_of(u);
                let is_delete = u.name == "DeleteItemField";
                let append = u.name == "AppendToItemField";
                if ext {
                    let val = container.and_then(|c| c.t("ExtendedProperty")).and_then(|e| e.t_text("Value")).and_then(|v| v.parse::<i64>().ok());
                    match (name.as_str(), val) {
                        ("0x1090", Some(v)) => flags = flags.with_follow_up(v as i32),
                        // Apple Mail removes a flag this way.
                        ("0x1090", None) if is_delete => flags = flags.with_follow_up(NOT_FLAGGED),
                        ("0x0e07", Some(v)) => {
                            flags = if v & 1 != 0 { flags.with(Flags::SEEN) } else { flags.without(Flags::SEEN) };
                            flags = if v & 8 != 0 { flags.with(Flags::DRAFT) } else { flags.without(Flags::DRAFT) };
                        }
                        _ => {}
                    }
                    continue;
                }
                let el = container.and_then(|c| c.children.iter().find(|x| x.name == name));
                match name.as_str() {
                    "PolicyTag" | "ArchiveTag" => continue,
                    "IsRead" if kind == ItemKind::Message => {
                        let v = el.map(|e| e.trimmed() == "true").unwrap_or(false) && !is_delete;
                        flags = if v { flags.with(Flags::SEEN) } else { flags.without(Flags::SEEN) };
                    }
                    "Flag" => {
                        let f = if is_delete { FollowUp::Clear } else { el.and_then(|f| parse_flag(f, &ctx.tz.zone())).unwrap_or(FollowUp::Clear) };
                        flags = flags.with_follow_up(match f {
                            FollowUp::Flagged { .. } => FLAGGED,
                            FollowUp::Complete { .. } => COMPLETE,
                            FollowUp::Clear => NOT_FLAGGED,
                        });
                        follow_up = Some(f);
                    }
                    "Categories" => {
                        if is_delete {
                            keywords.retain(|k| k.starts_with('$') || k.starts_with('\\'));
                        } else if let Some(e) = el {
                            let mut new = categories_of(e);
                            // Keep protocol keywords (`$Forwarded`, ...) the client does not see.
                            let hidden: Vec<String> = item.keywords.iter().filter(|k| k.starts_with('$') || k.starts_with('\\')).cloned().collect();
                            if append {
                                let mut cur: Vec<String> = keywords.clone();
                                cur.append(&mut new);
                                cur.dedup();
                                keywords = cur;
                            } else {
                                new.extend(hidden);
                                keywords = new;
                            }
                        }
                    }
                    "Subject" => {
                        subject = if is_delete { String::new() } else { el.map(|e| e.trimmed().to_owned()).unwrap_or_default() };
                        if kind == ItemKind::Message {
                            load(&mut doc).await?;
                            if let Some(d) = doc.as_mut() {
                                d.subject = subject.clone();
                                doc_dirty = true;
                            }
                        } else {
                            props_dirty = true;
                        }
                    }
                    "DisplayName" | "Members" if is_dl => {
                        let (dl_name, dl_members) = dl.get_or_insert_with(|| {
                            (item.props.get("display_name").and_then(|v| v.as_str()).unwrap_or(&item.subject).to_owned(), crate::distlist::members_of(&item.props))
                        });
                        if name == "DisplayName" {
                            *dl_name = if is_delete { String::new() } else { el.map(|e| e.trimmed().to_owned()).unwrap_or_default() };
                        } else if is_delete {
                            dl_members.clear();
                        } else {
                            let add = match el {
                                Some(e) => dl_members_of(ctx, e)?,
                                None => Vec::new(),
                            };
                            if append {
                                crate::distlist::append(dl_members, add);
                            } else {
                                *dl_members = add;
                            }
                        }
                        props_dirty = true;
                    }
                    n if kind == ItemKind::Message => {
                        load(&mut doc).await?;
                        let d = doc.as_mut().expect("loaded");
                        match (n, el) {
                            ("Body", Some(e)) if append => {
                                if e.attr("BodyType") == Some("HTML") {
                                    d.html = Some(format!("{}{}", d.html.clone().unwrap_or_default(), e.text));
                                } else {
                                    d.text = Some(format!("{}{}", d.text.clone().unwrap_or_default(), e.text));
                                }
                            }
                            ("Body", Some(e)) => {
                                d.text = None;
                                d.html = None;
                                apply_body(d, e);
                            }
                            ("Body", None) => {
                                d.text = Some(String::new());
                                d.html = None;
                            }
                            ("Importance", e) => d.importance = e.map(|e| e.trimmed().to_owned()),
                            ("Sensitivity", e) => d.sensitivity = e.map(|e| e.trimmed().to_owned()),
                            ("ToRecipients", e) => set_recipients(&mut d.to, e, append),
                            ("CcRecipients", e) => set_recipients(&mut d.cc, e, append),
                            ("BccRecipients", e) => set_recipients(&mut d.bcc, e, append),
                            ("ReplyTo", e) => set_recipients(&mut d.reply_to, e, append),
                            ("From", e) => d.from = e.and_then(person_of),
                            ("IsReadReceiptRequested", e) => {
                                if !item.flags.contains(Flags::DRAFT) {
                                    return Err(sent_property_error("message:IsReadReceiptRequested"));
                                }
                                d.read_receipt_to = (!is_delete && e.is_some_and(|e| e.trimmed() == "true"))
                                    .then(|| format!("<{}>", ctx.caller.primary_address));
                            }
                            ("IsDeliveryReceiptRequested", e) => {
                                if !item.flags.contains(Flags::DRAFT) {
                                    return Err(sent_property_error("message:IsDeliveryReceiptRequested"));
                                }
                                if is_delete {
                                    d.delivery_receipt_to = None;
                                    origin_change = Some(None);
                                } else {
                                    let requested = e.is_some_and(|e| e.trimmed() == "true");
                                    d.delivery_receipt_to = requested.then(|| format!("<{}>", ctx.caller.primary_address));
                                    origin_change = Some(Some(requested));
                                }
                            }
                            _ => continue,
                        }
                        doc_dirty = true;
                    }
                    n => {
                        // Calendar / contact / other: props keyed by element name.
                        if is_delete {
                            props::delete_field(&mut p, n);
                        } else if let Some(c) = container {
                            props::apply_element(&[props::CAL, props::CONTACT, props::TASK, props::COMMON], c, &mut p, &ctx.tz.zone());
                            check_percent_complete(&p)?;
                        }
                        props_dirty = true;
                    }
                }
            }
            let kw_changed = keywords != item.keywords;
            if doc_dirty {
                let raw = mime::build(doc.as_ref().expect("dirty doc is loaded"), true);
                item = replace_content(ctx, &item, &raw, flags, &keywords).await?;
            } else if props_dirty {
                let visible: Vec<String> = keywords.iter().filter(|k| !k.starts_with(['$', '\\'])).cloned().collect();
                let mut typed = props::merge_view(&item.item_class, &item.props, &p, &subject, &visible, ctx.owa);
                if let Some((name, members)) = dl.take() {
                    typed = crate::distlist::to_props(Some(&item.props), &name, &members);
                    subject = name;
                }
                if let Some(master) = series.take() {
                    let original = props::occurrence_start(&item).and_then(|t| DateTime::from_timestamp(t, 0)).ok_or_else(|| EwsError::new("ErrorItemNotFound"))?;
                    let stored = update_occurrence(ctx, &master, &ex_pim::CalendarItem::from_props(&typed), original, send).await?;
                    // The response names the occurrence, with the series' new change key.
                    let mut x = Out::new();
                    x.start("m:Items", &[]);
                    x.start("t:CalendarItem", &[]);
                    let mut named = stored;
                    named.props = json!({ props::OCCURRENCE_KEY: {"type": "Exception", "original": original.timestamp()} });
                    render::write_item_id(ctx, &mut x, "t:ItemId", &named);
                    x.end("t:CalendarItem");
                    x.end("m:Items");
                    x.start("m:ConflictResults", &[]);
                    x.el("t:Count", "0");
                    x.end("m:ConflictResults");
                    return Ok(x.finish());
                }
                let mut outbox = None;
                if let Some(send) = send {
                    // The organizer's edit sends the update, or the cancellations of the removed attendees.
                    let h = super::meeting::host(ctx).await?;
                    let owner = super::meeting::owner(&h, ctx)?;
                    let old = ex_pim::CalendarItem::from_props(&item.props);
                    let edited = ex_pim::CalendarItem::from_props(&typed);
                    let (c, out) = ex_assist::organizer::on_update(&owner, &old, edited, send).map_err(super::meeting::assist_error)?;
                    typed = c.to_props();
                    outbox = Some((h, owner, out));
                }
                // Completing a recurring task stores a completed copy (the one-off) and moves the
                // master to its next instance; `UpdateItem.SaveTask` answers with the one-off.
                if kind == ItemKind::Task {
                    let old = ex_pim::Task::from_props(&item.props);
                    let new = ex_pim::Task::from_props(&typed);
                    if let Some(done) = crate::taskrec::complete(&old, &new, chrono::Utc::now()) {
                        let master = ctx.store().update_props(ctx.aid(), item.id, &subject, &done.master.to_props()).await?;
                        item = match done.one_off {
                            Some(one) => {
                                let created = ctx
                                    .store()
                                    .create_item(ctx.aid(), master.folder_id, NewItem { item_class: master.item_class.clone(), subject: subject.clone(), props: one.to_props(), flags: master.flags, keywords: keywords.clone() })
                                    .await?;
                                ctx.store().item(ctx.aid(), created.id).await.unwrap_or(created)
                            }
                            None => master,
                        };
                        let mut x = Out::new();
                        x.raw(&item_ref_xml(ctx, &item));
                        x.start("m:ConflictResults", &[]);
                        x.el("t:Count", "0");
                        x.end("m:ConflictResults");
                        return Ok(x.finish());
                    }
                }
                item = ctx.store().update_props(ctx.aid(), item.id, &subject, &typed).await?;
                if let Some((h, owner, out)) = outbox {
                    out.send(&h, &owner, ctx.caller.id).await.map_err(super::meeting::assist_error)?;
                    item = ctx.store().item(ctx.aid(), item.id).await.unwrap_or(item);
                }
                if flags != item.flags || kw_changed {
                    item = ctx.store().set_flags(ctx.aid(), item.id, flags, Some(&keywords)).await?;
                }
            } else if flags != item.flags || kw_changed {
                item = ctx.store().set_flags(ctx.aid(), item.id, flags, Some(&keywords)).await?;
            }
            // The dates of a flag set or completed by this update (`Item.SetFlag(start, due)`, `Item.CompleteFlag(time)`).
            if let Some(f @ (FollowUp::Flagged { .. } | FollowUp::Complete { .. })) = follow_up.take() {
                item = ctx.store().set_follow_up(ctx.aid(), item.id, f).await?;
            }
            // The extended properties are written to the store object after the item's own properties.
            if let Some(updated) = crate::extprops::apply_item(ctx, item.id, &ext_changes).await? {
                item = updated;
            }
            match origin_change {
                Some(Some(requested)) => {
                    let blob = ex_store::PropBlob { tag: send::ORIGINATOR_DELIVERY_REPORT, value: vec![u8::from(requested)] };
                    item = ctx.store().set_item_overlay(ctx.aid(), item.id, &[blob], &[]).await?;
                }
                Some(None) => {
                    item = ctx.store().set_item_overlay(ctx.aid(), item.id, &[], &[0x0023]).await?;
                }
                None => {}
            }
            if kind == ItemKind::Message && matches!(disposition, Some("SendOnly" | "SendAndSaveCopy")) {
                let target = match saved {
                    Some(s) => Some(resolve_folder(ctx, s, need::CREATE).await?.1.id),
                    None => None,
                };
                if send::hold_if_deferred(ctx, &item, disposition == Some("SendAndSaveCopy"), target).await? {
                    return Ok("<m:Items/><m:ConflictResults><t:Count>0</t:Count></m:ConflictResults>".into());
                }
                if super::forward_meeting::send(ctx, &item, disposition == Some("SendOnly")).await? {
                    return Ok("<m:Items/><m:ConflictResults><t:Count>0</t:Count></m:ConflictResults>".into());
                }
                let raw = ctx.store().item_content(&item).await?;
                send::submit_item(ctx, item.id, &raw).await?;
                Box::pin(super::respond::apply_status(ctx, &item)).await;
                if disposition == Some("SendAndSaveCopy") {
                    let sent = match target {
                        Some(t) => t,
                        None => ctx.store().folder_by_role(ctx.aid(), FolderRole::SentItems).await?.id,
                    };
                    let moved = ctx.store().move_item(ctx.aid(), item.id, sent).await?;
                    item = ctx.store().set_flags(ctx.aid(), moved.id, moved.flags.with(Flags::SEEN).without(Flags::DRAFT), None).await?;
                    // A sent message is answered without an
                    // item (`SendMessage`), unless the JSON request has an `ItemShape` (`SendMessageAndReturnProperties`).
                    // Lab: `<m:Items/>` over EWS, `"Items": null` to OWA.
                    if req.attr("OwaItemShape").is_none() {
                        return Ok("<m:Items/><m:ConflictResults><t:Count>0</t:Count></m:ConflictResults>".into());
                    }
                } else {
                    // SendOnly: the submitted message is not kept (no Recoverable Items entry).
                    ctx.store().purge_item(ctx.aid(), item.id).await?;
                    return Ok("<m:Items/><m:ConflictResults><t:Count>0</t:Count></m:ConflictResults>".into());
                }
            }
            let mut x = Out::new();
            x.raw(&item_ref_xml(ctx, &item));
            x.start("m:ConflictResults", &[]);
            x.el("t:Count", "0");
            x.end("m:ConflictResults");
            Ok(x.finish())
        }
        .await;
        message(&mut o, "UpdateItemResponseMessage", r);
    }
    close(&mut o, "UpdateItem");
    Ok(o.finish())
}

/// Stores the edited occurrence as a modified occurrence of the series `master` and sends the organizer's update.
// UpdateItem's `SendMeetingMessageOnUpdate` for the series.
async fn update_occurrence(ctx: &Ctx, master: &Item, edited: &ex_pim::CalendarItem, original: DateTime<chrono::Utc>, send: Option<ex_assist::organizer::Send>) -> R<Item> {
    let old = ex_pim::CalendarItem::from_props(&master.props);
    let mut new = old.clone();
    let exception = old.exception_of(edited, original);
    new.exceptions.retain(|e| e.original_start != Some(original));
    new.exceptions.push(exception);
    new.exceptions.sort_by_key(|e| e.original_start);
    let mut pending = None;
    if let Some(send) = send {
        let h = super::meeting::host(ctx).await?;
        let owner = super::meeting::owner(&h, ctx)?;
        let (c, outbox) = ex_assist::organizer::on_update_occurrence(&owner, &old, new, original, send).map_err(super::meeting::assist_error)?;
        new = c;
        pending = Some((h, owner, outbox));
    }
    let mut stored = ctx.store().update_props(ctx.aid(), master.id, &master.subject, &new.to_props()).await?;
    if let Some((h, owner, request)) = pending {
        request.send(&h, &owner, ctx.caller.id).await.map_err(super::meeting::assist_error)?;
        stored = ctx.store().item(ctx.aid(), master.id).await.unwrap_or(stored);
    }
    Ok(stored)
}

fn set_recipients(target: &mut Vec<Person>, el: Option<&Node>, append: bool) {
    let new = el.map(render::parse_recipients).unwrap_or_default();
    if append {
        target.extend(new);
    } else {
        *target = new;
    }
}

// ------------------------------------------------------------------ DeleteItem / MoveItem / CopyItem / SendItem

pub async fn delete_item(ctx: &Ctx, req: &Node) -> R<String> {
    let dt = req.attr("DeleteType").unwrap_or("HardDelete").to_owned();
    if !matches!(dt.as_str(), "HardDelete" | "SoftDelete" | "MoveToDeletedItems") {
        return Err(EwsError::new("ErrorInvalidRequest"));
    }
    let mut o = Out::new();
    open(&mut o, "DeleteItem");
    let nodes = item_id_nodes(req)?;
    let batch = is_batch_delete(ctx, &nodes);
    for n in nodes {
        let r: R<String> = async {
            let (ctx, it, folder) = resolve_any(ctx, n, need::DELETE).await?;
            let cancel = if render::kind_of(&it.item_class) == ItemKind::Calendar { Some(super::meeting::require_cancellations(req)?) } else { None };
            if render::kind_of(&it.item_class) == ItemKind::Task {
                match req.attr("AffectedTaskOccurrences") {
                    None => return Err(EwsError::msg("ErrorAffectedTaskOccurrencesRequired", "AffectedTaskOccurrences attribute is required for Task items.")),
                    Some("SpecifiedOccurrenceOnly") => {
                        let master = crate::taskrec::delete_current(&ex_pim::Task::from_props(&it.props), chrono::Utc::now()).map_err(|()| {
                            EwsError::msg("ErrorCannotDeleteTaskOccurrence", "Deleting a task occurrence is not permitted on non-recurring tasks, on the last occurrence of a recurring task or on a regenerating task.")
                        })?;
                        ctx.store().update_props(ctx.aid(), it.id, &it.subject, &master.to_props()).await?;
                        return Ok(String::new());
                    }
                    Some(_) => {}
                }
            }
            if let Some(sel) = occurrence_selector(n)? {
                // Deleting one occurrence removes it from the series.
                let occ = occurrence_of(&it, sel)?;
                let when = props::occurrence_start(&occ).and_then(|t| DateTime::from_timestamp(t, 0)).ok_or_else(|| EwsError::new("ErrorItemNotFound"))?;
                let mut c = ex_pim::CalendarItem::from_props(&it.props);
                if let Some(mode) = cancel {
                    let h = super::meeting::host(&ctx).await?;
                    let owner = super::meeting::owner(&h, &ctx)?;
                    c = ex_assist::organizer::on_delete_occurrence(&h, &owner, ctx.caller.id, &c, when, mode).await.map_err(super::meeting::assist_error)?;
                } else {
                    c.exceptions.retain(|e| e.original_start != Some(when));
                    if !c.deleted_occurrences.contains(&when) {
                        c.deleted_occurrences.push(when);
                    }
                }
                ctx.store().update_props(ctx.aid(), it.id, &it.subject, &c.to_props()).await?;
                return Ok(String::new());
            }
            if let Some(mode) = cancel {
                let h = super::meeting::host(&ctx).await?;
                let owner = super::meeting::owner(&h, &ctx)?;
                ex_assist::organizer::on_delete(&h, &owner, ctx.caller.id, &ex_pim::CalendarItem::from_props(&it.props), mode).await.map_err(super::meeting::assist_error)?;
            }
            // Associated items can only be hard deleted.
            if it.flags.contains(Flags::ASSOCIATED) && dt != "HardDelete" {
                return Err(EwsError::msg("ErrorInvalidOperation", "The DisposalType must be set to HardDelete when deleting associated items."));
            }
            match dt.as_str() {
                "HardDelete" => ctx.store().purge_item(ctx.aid(), it.id).await.map_err(super::folders::delete_error)?,
                // DeleteItemFlags.SoftDelete: the item goes to Recoverable Items\Deletions; inside Recoverable Items it is destroyed
                // (`Store::delete_item`; lab). A full Recoverable Items quota fails with ErrorCannotDeleteObject (lab).
                "SoftDelete" => ctx.store().delete_item(ctx.aid(), it.id).await.map_err(super::folders::delete_error)?,
                // MoveToDeletedItems: `Folder.MoveObjects` into Deleted Items (an item already there stays; lab). From Recoverable
                // Items the item is recovered into Deleted Items (lab).
                _ => {
                    let deleted = ctx.store().folder_by_role(ctx.aid(), FolderRole::DeletedItems).await?;
                    if it.folder_id == deleted.id {
                    } else if render::is_dumpster(&folder) {
                        ctx.store().recover_item(ctx.aid(), it.id, Some(deleted.id)).await?;
                    } else {
                        ctx.store().move_item(ctx.aid(), it.id, deleted.id).await?;
                    }
                }
            }
            Ok(String::new())
        }
        .await;
        let r = match r {
            Err(e) if batch && e.code == "ErrorItemNotFound" => Ok(String::new()),
            r => r,
        };
        message(&mut o, "DeleteItemResponseMessage", r);
    }
    close(&mut o, "DeleteItem");
    Ok(o.finish())
}

pub async fn move_or_copy(ctx: &Ctx, req: &Node, is_move: bool) -> R<String> {
    let to = require(req.m("ToFolderId"), "ToFolderId")?.children.first().ok_or_else(|| EwsError::new("ErrorInvalidFolderId"))?;
    let name = if is_move { "MoveItem" } else { "CopyItem" };
    let mut o = Out::new();
    open(&mut o, name);
    for n in item_id_nodes(req)? {
        let r: R<String> = async {
            let (sctx, it, src_folder) = resolve_any(ctx, n, if is_move { need::DELETE | need::READ } else { need::READ }).await?;
            let (dctx, dest) = resolve_folder(ctx, to, need::CREATE).await?;
            if !is_move {
                send::check_write_quota(&dctx).await?;
            }
            // Lab: moving an item into the folder it is in succeeds without a result (an empty `Items`).
            if is_move && sctx.aid() == dctx.aid() && it.folder_id == dest.id {
                let mut x = Out::new();
                x.empty("m:Items", &[]);
                return Ok(x.finish());
            }
            let moved = Box::pin(async { if sctx.aid() == dctx.aid() {
                // Moving out of Recoverable Items recovers the item (lab: MoveItem from Deletions).
                if is_move && render::is_dumpster(&src_folder) { sctx.store().recover_item(sctx.aid(), it.id, Some(dest.id)).await } else if is_move { sctx.store().move_item(sctx.aid(), it.id, dest.id).await } else { sctx.store().copy_item(sctx.aid(), it.id, dest.id).await }
            } else {
                // Between mailboxes the item is copied (and the source removed for a move).
                copy_across(&sctx, &it, &dctx, &dest, is_move).await
            } });
            // The copy in another mailbox is one save (lab: CreatedEvent only).
            let res = ex_store::events::one_save(moved).await;
            let res = res.map_err(|e| match e {
                ex_store::Error::QuotaExceeded(_) => EwsError::from(e),
                e => EwsError::msg("ErrorMoveCopyFailed", e.to_string()),
            })?;
            Ok(item_ref_xml(&dctx, &res))
        }
        .await;
        message(&mut o, &format!("{name}ResponseMessage"), r);
    }
    close(&mut o, name);
    Ok(o.finish())
}

pub async fn send_item(ctx: &Ctx, req: &Node) -> R<String> {
    let save = req.attr_bool("SaveItemToFolder").unwrap_or(false);
    let saved = req.m("SavedItemFolderId").and_then(|s| s.children.first());
    let mut o = Out::new();
    open(&mut o, "SendItem");
    for n in item_id_nodes(req)? {
        let r: R<String> = async {
            let (ctx, it, _) = resolve_any(ctx, n, need::READ).await?;
            // Lab: SendItem is a write operation, the id must carry its ChangeKey.
            if n.attr("ChangeKey").is_none() {
                return Err(EwsError::msg("ErrorChangeKeyRequiredForWriteOperations", "ChangeKey is required for this operation."));
            }
            if render::kind_of(&it.item_class) != ItemKind::Message {
                return Err(EwsError::new("ErrorInvalidOperation"));
            }
            let raw = ctx.store().item_content(&it).await.map_err(|_| EwsError::new("ErrorItemCorrupt"))?;
            let target = match saved {
                Some(s) if save => Some(resolve_folder(&ctx, s, need::CREATE).await?.1.id),
                _ => None,
            };
            if send::hold_if_deferred(&ctx, &it, save, target).await? {
                return Ok(String::new());
            }
            if super::forward_meeting::send(&ctx, &it, !save).await? {
                return Ok(String::new());
            }
            send::submit_item(&ctx, it.id, &raw).await?;
            Box::pin(super::respond::apply_status(&ctx, &it)).await;
            if save {
                let dest = match saved {
                    Some(s) => resolve_folder(&ctx, s, need::CREATE).await?.1,
                    None => ctx.store().folder_by_role(ctx.aid(), FolderRole::SentItems).await?,
                };
                let moved = ctx.store().move_item(ctx.aid(), it.id, dest.id).await?;
                ctx.store().set_flags(ctx.aid(), moved.id, moved.flags.with(Flags::SEEN).without(Flags::DRAFT), None).await?;
            } else {
                ctx.store().purge_item(ctx.aid(), it.id).await?;
            }
            Ok(String::new())
        }
        .await;
        message(&mut o, "SendItemResponseMessage", r);
    }
    close(&mut o, "SendItem");
    Ok(o.finish())
}


/// Copies an item into a folder of another mailbox (MIME items keep their content, others their properties).
async fn copy_across(src: &Ctx, it: &Item, dst: &Ctx, dest: &Folder, remove_source: bool) -> Result<Item, ex_store::Error> {
    let new = if it.blob.is_some() {
        let raw = src.store().item_content(it).await?;
        dst.store().append_message(dst.aid(), dest.id, &raw, it.flags, &it.keywords, None).await?
    } else {
        dst.store()
            .create_item(dst.aid(), dest.id, NewItem { item_class: it.item_class.clone(), subject: it.subject.clone(), props: it.props.clone(), flags: it.flags, keywords: it.keywords.clone() })
            .await?
    };
    if remove_source {
        // Moved between the user's own mailbox and archive, the message lives on; to anybody else's it leaves this one.
        let archive = |id: i64| async move { src.store().archive_of(id).await.map(|l| l.map(|l| l.archive_id)) };
        if archive(src.aid()).await? == Some(dst.aid()) || archive(dst.aid()).await? == Some(src.aid()) {
            src.store().destroy_item(src.aid(), it.id).await?;
        } else {
            src.store().purge_item(src.aid(), it.id).await?;
        }
    }
    Ok(new)
}

/// A value outside 0..=100 is `ErrorInvalidPercentCompleteValue`.
fn check_percent_complete(v: &serde_json::Value) -> Result<(), EwsError> {
    match v.get("PercentComplete").and_then(serde_json::Value::as_f64) {
        Some(p) if !(0.0..=100.0).contains(&p) => Err(EwsError::new("ErrorInvalidPercentCompleteValue")),
        _ => Ok(()),
    }
}

/// The members of a `t:Members` element (`DistributionList` of CreateItem, `Members` of UpdateItem).
fn dl_members(ctx: &Ctx, n: &Node) -> R<Vec<crate::distlist::Member>> {
    crate::distlist::parse_members(n, &|d| ctx.state.accepted_domains().is_internal(d), &|id| ids::decode_item(id).ok().filter(|d| d.guid == ctx.ids.guid).map(|d| d.id))
}

/// `Members` of an update: the element itself, or the `Members` child of a `DistributionList` container.
fn dl_members_of(ctx: &Ctx, e: &Node) -> R<Vec<crate::distlist::Member>> {
    dl_members(ctx, e)
}
