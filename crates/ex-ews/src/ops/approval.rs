//! `CreateItem` of `ApproveRequestItem`, `RejectRequestItem` (the moderator's decision on an approval request) and
//! `VotingResponseItem` (a vote on a message with voting buttons).
//!
//! Exchange makes the answer with `MessageItem.CreateVotingResponse` (`VotingResponse`): subject "<option>: " + the
//! normalized subject, the recipients from Reply-To, `PidTagReportTag` copied from the request, `PidLidVerbResponse` the option,
//! `PidLidIsVotingResponse` 1, class `...Approval.Reply.Approve` / `.Reject` for an approval request, no body and no
//! attachments of its own. Sent, it reaches the arbitration mailbox with those properties in its TNEF (see
//! `ex_smtp::item_vote`: here they travel in process) and the request is marked as answered with the option number.

use super::items::item_ref_xml;
use super::respond;
use crate::{
    Ctx,
    access::need,
    error::{EwsError, R},
    mime::{self, MimeDoc, Person},
    render::{self, resolve_folder, resolve_item_id},
    send,
    xml::Node,
};
use ex_smtp::forward as content;
use ex_store::{Flags, FolderRole, MessageUpdate, PropBlob};

const APPROVAL_REQUEST: &str = "IPM.Note.Microsoft.Approval.Request";

/// `ObjectClass.IsOfClass`.
fn is_of_class(class: &str, base: &str) -> bool {
    class.len() >= base.len() && class[..base.len()].eq_ignore_ascii_case(base) && (class.len() == base.len() || class.as_bytes()[base.len()] == b'.')
}

fn invalid_operation(text: &str) -> EwsError {
    EwsError::msg("ErrorInvalidOperation", text)
}

/// The subject without the prefix the approval request adds (`SubjectPrefix` "Approval requested: ": the request's normalized
/// subject is the original's subject); else the normalized subject.
fn normalized(subject: &str) -> &str {
    match subject.strip_prefix("Approval requested:") {
        Some(rest) => rest.trim_start(),
        None => content::normalized_subject(subject),
    }
}

pub async fn create(ctx: &Ctx, n: &Node, disposition: Option<&str>, saved: Option<&Node>) -> R<String> {
    let Some(disp) = disposition else {
        return Err(EwsError::msg("ErrorMessageDispositionRequired", "MessageDisposition attribute is required for this operation."));
    };
    if !matches!(disp, "SaveOnly" | "SendOnly" | "SendAndSaveCopy") {
        return Err(EwsError::msg("ErrorInvalidRequest", "MessageDisposition is invalid."));
    }
    let voting = n.name == "VotingResponseItem";
    // A response text is required.
    let given_response = if voting {
        match n.t_text("Response").filter(|r| !r.is_empty()) {
            Some(r) => Some(r.to_owned()),
            None => return Err(invalid_operation("Invalid voting response.")),
        }
    } else {
        None
    };
    let r = n.t("ReferenceItemId").ok_or_else(|| EwsError::new("ErrorInvalidIdMalformed"))?;
    let (tctx, orig, _) = resolve_item_id(ctx, r.attr("Id").unwrap_or_default(), r.attr("ChangeKey"), need::EDIT).await?;
    if render::kind_of(&orig.item_class) != render::ItemKind::Message {
        return Err(EwsError::new("ErrorInvalidReferenceItem"));
    }
    let options = ex_smtp::item_options(&ctx.state, tctx.aid(), orig.id).await.unwrap_or_default();
    // The class and exactly two voting options.
    let valid_request = is_of_class(&orig.item_class, APPROVAL_REQUEST) && options.len() == 2;
    let (option, index) = if voting {
        // An approval request is answered with the approval items.
        if options.is_empty() || valid_request {
            return Err(invalid_operation("Item type not a valid voting request."));
        }
        let response = given_response.unwrap_or_default();
        let Some(i) = options.iter().position(|o| *o == response) else { return Err(invalid_operation("Invalid voting response.")) };
        (response, i)
    } else {
        if !valid_request {
            return Err(invalid_operation("Item type not a valid approval request."));
        }
        // A verb already executed (1..99) decided it.
        if let Ok(Some((verb, _))) = tctx.store().last_verb(tctx.aid(), orig.id).await
            && (1..100).contains(&verb)
        {
            return Err(invalid_operation("The approval request has already been decided."));
        }
        // ... as does the `ApprovalDecision` the recall stamped (the request is then in Deleted Items under another id).
        if ex_smtp::item_decision(&ctx.state, tctx.aid(), orig.id).await.is_some_and(|d| (1..100).contains(&d.decision)) {
            return Err(invalid_operation("The approval request has already been decided."));
        }
        let i = usize::from(n.name != "ApproveRequestItem");
        (options[i].clone(), i)
    };
    let verb = i32::try_from(index + 1).unwrap_or(1);
    let class = if is_of_class(&orig.item_class, APPROVAL_REQUEST) {
        Some(if index == 0 { "IPM.Note.Microsoft.Approval.Reply.Approve" } else { "IPM.Note.Microsoft.Approval.Reply.Reject" })
    } else {
        None
    };
    let overlay = tctx.store().item_overlay(tctx.aid(), orig.id).await.unwrap_or_default();
    let report_tag = match crate::extprops::value_in(&overlay, 0x0031, 0x0102) {
        Some(ex_rules::props::PropValue::Binary(b)) => b,
        _ => Vec::new(),
    };

    let raw = tctx.store().item_content(&orig).await.map_err(|_| EwsError::new("ErrorItemNotFound"))?;
    let o = mime::parse_doc(&raw, false);
    let me = ctx.caller.primary_address.clone();
    let mut d = MimeDoc { subject: format!("{option}: {}", normalized(&o.subject)), ..Default::default() };
    d.from = Some(Person { name: ctx.caller.display_name.clone(), email: me });
    d.to = if !o.reply_to.is_empty() { o.reply_to.clone() } else { o.sender.iter().chain(o.from.iter()).take(1).cloned().collect() };
    // What the client set on the response object is applied to the new item (`UpdateNewItem`).
    let given = |name: &str| n.t(name).map(render::parse_recipients);
    if let Some(t) = given("ToRecipients") {
        d.to = t;
    }
    if let Some(c) = given("CcRecipients") {
        d.cc = c;
    }
    if let Some(b) = given("BccRecipients") {
        d.bcc = b;
    }
    if let Some(s) = n.t_text("Subject").filter(|s| !s.is_empty()) {
        d.subject = s.to_owned();
    }
    d.message_id = Some(format!("{}@{}", uuid::Uuid::new_v4(), ctx.state.config.hostname));
    d.date = Some(chrono::Utc::now().timestamp());
    // The body is the client's (the decision's comment); the vote carries none of its own and no attachments.
    let body = n.t("Body").or_else(|| n.t("NewBodyContent")).map(|b| {
        let html = b.attr("BodyType") == Some("HTML");
        let text = if html { crate::htmltext::html_to_text(&b.text) } else { b.text.clone() };
        content::Body::new(html.then_some(b.text.as_str()), text)
    });
    let above = match body {
        Some(b) => content::Above { html: b.fragment(), text: b.text().trim_end().to_owned() },
        None => content::Above { html: None, text: String::new() },
    };
    let mut nm = mime::build_head(&d);
    nm.extend_from_slice(content::thread_topic(&d.subject).as_bytes());
    nm.extend_from_slice(content::thread_headers(&raw, chrono::Utc::now()).as_bytes());
    nm.extend_from_slice(b"MIME-Version: 1.0\r\n");
    nm.extend_from_slice(&content::entity(&above, &content::Body::new(None, String::new()), &[]));

    if disp == "SaveOnly" {
        let (sctx, folder) = match saved {
            Some(s) => resolve_folder(ctx, s, need::CREATE).await?,
            None => {
                let own = ctx.own();
                let f = own.store().folder_by_role(own.aid(), FolderRole::Drafts).await?;
                (own, f)
            }
        };
        send::check_write_quota(&sctx).await?;
        let flags = if folder.role() == Some(FolderRole::Drafts) { Flags(0).with(Flags::DRAFT).with(Flags::SEEN) } else { Flags(0) };
        let item = sctx.store().append_message(sctx.aid(), folder.id, &nm, flags, &[], None).await?;
        stamp(&sctx, item.id, class, &option, &report_tag).await;
        respond::record_verb(&sctx, &item, &tctx, &orig, verb, 261).await;
        return Ok(item_ref_xml(&sctx, &item));
    }
    let dest = match saved {
        Some(s) if disp == "SendAndSaveCopy" => Some(resolve_folder(ctx, s, need::CREATE).await?),
        _ => None,
    };
    let vote = ex_smtp::Vote { response: option.clone(), report_tag: report_tag.clone() };
    let sent = send::submit_with_vote(ctx, &nm, Some(vote)).await?;
    if disp == "SendAndSaveCopy" {
        let (cctx, folder) = match dest {
            Some((c, f)) => (c, Some(f.id)),
            None => (ctx.own(), None),
        };
        let copy = send::save_copy(&cctx, &sent, folder).await?;
        stamp(&cctx, copy.id, class, &option, &report_tag).await;
    } else if let Some(kept) = send::keep_unsaved(ctx, &sent).await {
        stamp(&ctx.own(), kept.id, class, &option, &report_tag).await;
    }
    let _ = tctx.store().mark_answered(tctx.aid(), orig.id, verb, chrono::Utc::now()).await;
    Ok("<m:Items/>".to_owned())
}

/// The properties of a voting response item: its class, `PidLidVerbResponse`, `PidLidIsVotingResponse` and `PidTagReportTag`.
async fn stamp(ctx: &Ctx, item_id: i64, class: Option<&str>, option: &str, report_tag: &[u8]) {
    use ex_rules::props::{PropValue, Style};
    use ex_rules::wire::Writer;
    let blob = |tag: u32, v: PropValue| {
        let mut w = Writer::new();
        v.write(&mut w, Style::Nspi);
        PropBlob { tag, value: w.into_vec() }
    };
    let common = uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046);
    let keys = [ex_store::NamedPropKey::Lid { guid: common, lid: 0x8524 }, ex_store::NamedPropKey::Lid { guid: common, lid: 0x851A }];
    let mut set = vec![blob(0x0031_0102, PropValue::Binary(report_tag.to_vec()))];
    if let Ok(ids) = ctx.store().named_property_ids(ctx.aid(), &keys, true).await {
        if let Some(Some(id)) = ids.first() {
            set.push(blob(u32::from(*id) << 16 | 0x001F, PropValue::Unicode(option.to_owned())));
        }
        if let Some(Some(id)) = ids.get(1) {
            set.push(blob(u32::from(*id) << 16 | 0x0003, PropValue::I32(1)));
        }
    }
    let up = MessageUpdate { item_class: class.map(str::to_owned), overlay_set: set, ..Default::default() };
    if let Err(e) = ctx.store().update_message(ctx.aid(), item_id, up).await {
        tracing::warn!(error = %e, "stamping the voting response failed");
    }
}
