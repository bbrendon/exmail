//! `CreateItem` of a response object: `ReplyToItem`, `ReplyAllToItem`, `ForwardItem`.
//!
//! Exchange builds the answer from the referenced message (`ReferenceItemId`): the subject gets the `RE: ` / `FW: `
//! prefix, the recipients come from the original (reply: its sender; reply all: sender and everyone else but the
//! caller), `In-Reply-To` / `References` link the message into the conversation, the body is the client's
//! `NewBodyContent` above the original, a reply carries the pictures the original shows and a forward all its attachments. Saved as a draft
//! (`SaveOnly`) or sent (`SendOnly`, `SendAndSaveCopy`); a sent answer marks the original as replied to / forwarded
//! (`PidTagLastVerbExecuted`, shown as the icon of the original).

use super::items::item_ref_xml;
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
use ex_store::{Flags, FolderRole, Item};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Reply,
    ReplyAll,
    Forward,
}

/// The subject of the forward of a calendar item: what the client wrote, else "FW: " and the item's.
pub(super) fn forward_subject(subject: &str, given: Option<&str>, custom: Option<&str>) -> String {
    given.filter(|s| !subject_is_only_prefix(s)).map(str::to_owned).unwrap_or_else(|| prefixed(subject, Kind::Forward, custom))
}

/// The subject of the answer: the prefix and the normalized subject of the original. `custom` is OWA's `SubjectPrefix`
/// (`CreateItem`: `ReplyForwardConfiguration.SubjectPrefix = Request.SubjectPrefix`), used in place of the default.
// Lab: "Re: RE: x" is answered as "RE: RE: x".
fn prefixed(subject: &str, kind: Kind, custom: Option<&str>) -> String {
    let prefix = custom.filter(|p| !p.is_empty()).unwrap_or(if kind == Kind::Forward { "FW: " } else { "RE: " });
    format!("{prefix}{}", content::normalized_subject(subject))
}

/// `SubjectProperty.ComputeSubjectPrefix`: a prefix is up to three letters then ": "; is nothing left after it?
/// The XML text of the subject arrives trimmed, so "Fw: " is "Fw:" here.
fn subject_is_only_prefix(s: &str) -> bool {
    let t = s.trim_end();
    t.strip_suffix(':').is_some_and(|l| (1..=3).contains(&l.chars().count()) && l.chars().all(char::is_alphabetic))
}

/// The recipients of a reply.
fn reply_recipients(o: &MimeDoc, all: bool, me: &str) -> (Vec<Person>, Vec<Person>) {
    let is_me = |p: &Person| p.email.eq_ignore_ascii_case(me);
    let answered = if o.reply_to.is_empty() { o.from.iter().cloned().collect() } else { o.reply_to.clone() };
    if !all {
        return (answered, Vec::new());
    }
    let (mut to, mut cc): (Vec<Person>, Vec<Person>) = (answered.into_iter().filter(|p| !is_me(p)).collect(), Vec::new());
    let keep_me = to.is_empty() && o.to.len() + o.cc.len() + o.bcc.len() <= 1;
    for (is_cc, p) in o.to.iter().map(|p| (false, p)).chain(o.cc.iter().map(|p| (true, p))) {
        let known = to.iter().chain(&cc).any(|k| k.email.eq_ignore_ascii_case(&p.email));
        if !p.email.is_empty() && !known && (keep_me || !is_me(p)) {
            if is_cc { cc.push(p.clone()) } else { to.push(p.clone()) }
        }
    }
    (to, cc)
}

/// A time in a .NET custom format (`h:mm tt`, `HH:mm`), what OWA's time option holds.
fn dotnet_time(t: chrono::NaiveDateTime, format: &str) -> String {
    use chrono::Timelike;
    let chars: Vec<char> = format.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let n = chars[i..].iter().take_while(|x| **x == c).count();
        let number = |v: u32| if n == 1 { v.to_string() } else { format!("{v:02}") };
        let half = if t.hour() < 12 { "AM" } else { "PM" };
        match c {
            'h' => out.push_str(&number(t.hour12().1)),
            'H' => out.push_str(&number(t.hour())),
            'm' => out.push_str(&number(t.minute())),
            's' => out.push_str(&number(t.second())),
            't' => out.push_str(if n == 1 { &half[..1] } else { half }),
            '\'' | '"' => {
                let end = chars[i + 1..].iter().position(|x| *x == c).map_or(chars.len(), |p| i + 1 + p);
                out.extend(&chars[i + 1..end]);
                i = end + 1;
                continue;
            }
            '\\' => {
                out.extend(chars.get(i + 1));
                i += 2;
                continue;
            }
            _ => out.extend(std::iter::repeat_n(c, n)),
        }
        i += n;
    }
    out
}

/// The block between the new text and the original, as HTML and as text.
// Not ported: the
// `When:` and `Where:` lines of a meeting message.
pub(super) fn quote_header(o: &MimeDoc, extra: &[(&str, String)], snap: &ex_directory::Snapshot, zone: &ex_cal::Zone, time_format: Option<&str>) -> (String, String) {
    let directory = |a: &str| {
        Some(match snap.resolve(a)? {
            ex_directory::Recipient::Mailbox(m) => m.display_name,
            ex_directory::Recipient::Group(g) => g.display_name,
            ex_directory::Recipient::Contact { display_name, .. } => display_name,
            ex_directory::Recipient::PublicFolder { .. } => return None,
        })
        .filter(|n| !n.trim().is_empty())
    };
    let name = |p: &Person| directory(&p.email).unwrap_or_else(|| if p.name.trim().is_empty() { p.email.clone() } else { p.name.clone() });
    // `GetParticipantDisplayString`: the address of someone outside follows the name.
    let author = |p: &Person| match directory(&p.email) {
        Some(n) => n,
        None => format!("{} <{}>", name(p), p.email),
    };
    let list = |l: &[Person]| l.iter().map(name).collect::<Vec<_>>().join("; ");
    let mut fields: Vec<(&str, String)> = Vec::new();
    let from = o.from.as_ref().map(author);
    let sender = o.sender.as_ref().map(author).filter(|s| from.as_ref().is_none_or(|f| !f.eq_ignore_ascii_case(s)));
    match (sender, from) {
        (Some(s), Some(f)) => fields.push(("From:", format!("{s} on behalf of {f}"))),
        (Some(a), None) | (None, Some(a)) => fields.push(("From:", a)),
        (None, None) => {}
    }
    if let Some(d) = o.date.and_then(|t| chrono::DateTime::from_timestamp(t, 0)) {
        let t = zone.to_local(d);
        let time = match time_format.filter(|f| !f.trim().is_empty()) {
            Some(f) => dotnet_time(t, f),
            None => t.format("%-I:%M:%S %p").to_string(),
        };
        fields.push(("Sent:", format!("{} {time}", t.format("%A, %B %-d, %Y"))));
    }
    if !o.to.is_empty() {
        fields.push(("To:", list(&o.to)));
    }
    if !o.cc.is_empty() {
        fields.push(("Cc:", list(&o.cc)));
    }
    fields.push(("Subject:", o.subject.clone()));
    fields.extend(extra.iter().map(|(k, v)| (*k, v.clone())));
    let html = fields.iter().map(|(k, v)| format!("<b>{k}</b> {}", content::escape(v))).collect::<Vec<_>>().join("<br>\r\n");
    let text = fields.iter().map(|(k, v)| format!("{k} {}\r\n", v.replace(['\r', '\n'], " "))).collect();
    (
        format!(
            "<hr tabindex=\"-1\" style=\"display:inline-block; width:98%\">\r\n<div id=\"divRplyFwdMsg\" dir=\"ltr\">\
             <font face=\"Calibri, sans-serif\" color=\"#000000\" style=\"font-size:11pt\">{html}</font>\r\n<div>&nbsp;</div>\r\n</div>\r\n"
        ),
        text,
    )
}

pub async fn create(ctx: &Ctx, n: &Node, disposition: Option<&str>, saved: Option<&Node>) -> R<String> {
    let kind = match n.name.as_str() {
        "ReplyToItem" => Kind::Reply,
        "ReplyAllToItem" => Kind::ReplyAll,
        _ => Kind::Forward,
    };
    let Some(disp) = disposition else {
        return Err(EwsError::msg("ErrorMessageDispositionRequired", "MessageDisposition attribute is required for this operation."));
    };
    if !matches!(disp, "SaveOnly" | "SendOnly" | "SendAndSaveCopy") {
        return Err(EwsError::msg("ErrorInvalidRequest", "MessageDisposition is invalid."));
    }
    let r = n.t("ReferenceItemId").ok_or_else(|| EwsError::new("ErrorInvalidIdMalformed"))?;
    let (tctx, orig, _) = resolve_item_id(ctx, r.attr("Id").unwrap_or_default(), r.attr("ChangeKey"), need::READ).await?;
    if kind == Kind::Forward && ex_assist::calendar::is_calendar_class(&orig.item_class) {
        return super::forward_meeting::create(ctx, n, &orig, disp, saved).await;
    }
    if render::kind_of(&orig.item_class) != render::ItemKind::Message {
        return Err(EwsError::new("ErrorInvalidReferenceItem"));
    }
    let raw = tctx.store().item_content(&orig).await.map_err(|_| EwsError::new("ErrorItemNotFound"))?;
    let raw = ex_mapi::smime::opened(&raw, &orig.item_class).unwrap_or(raw);
    let mut o = mime::parse_doc(&raw, false);
    let rtf = render::rtf_body_into(&tctx, &orig, &mut o).await;
    let me = ctx.caller.primary_address.clone();

    // OWA's editor sends `Subject` = the bare prefix ("Fw: ") before the draft exists; a subject with no text after its prefix
    // (`SubjectProperty.ComputeSubjectPrefix`: normalized subject empty) says nothing, the answer keeps prefix + original subject.
    let given_subject = n.t_text("Subject").filter(|s| !subject_is_only_prefix(s));
    let mut d = MimeDoc { subject: given_subject.map(str::to_owned).unwrap_or_else(|| prefixed(&o.subject, kind, n.attr("SubjectPrefix"))), ..Default::default() };
    d.from = Some(Person { name: ctx.caller.display_name.clone(), email: me.clone() });
    // Recipients: what the client set on the response object wins; the rest follows the original.
    let given = |name: &str| n.t(name).map(render::parse_recipients);
    if kind != Kind::Forward {
        (d.to, d.cc) = reply_recipients(&o, kind == Kind::ReplyAll, &me);
    }
    if let Some(t) = given("ToRecipients") {
        d.to = t;
    }
    if let Some(c) = given("CcRecipients") {
        d.cc = c;
    }
    if let Some(b) = given("BccRecipients") {
        d.bcc = b;
    }
    // OWA's `UpdateResponseItemId`: the draft an earlier `SaveOnly` call made (`CreateItem.GetMessageToUpdate`). The answer is
    // written into that draft; a sent answer consumes it (Exchange sends the draft item itself and files it in Sent Items).
    let draft = match n.attr("UpdateResponseItemId") {
        Some(id) => resolve_item_id(ctx, id, None, need::EDIT).await.ok().filter(|(_, it, f)| it.flags.contains(Flags::DRAFT) && f.role() == Some(FolderRole::Drafts)),
        None => None,
    };
    if kind == Kind::Forward {
        d.importance = o.importance.clone().filter(|i| i != "Normal");
    }
    d.message_id = Some(format!("{}@{}", uuid::Uuid::new_v4(), ctx.state.config.hostname));
    d.date = Some(chrono::Utc::now().timestamp());

    // The body: `NewBodyContent` and the header block above the original, in the format of `NewBodyContent`, else of the
    // original. `Body` without it replaces all of that.
    let parser = mail_parser::MessageParser::default();
    let m = parser.parse(&raw).ok_or_else(|| EwsError::new("ErrorItemCorrupt"))?;
    let given_body = |b: &Node| {
        let html = b.attr("BodyType") == Some("HTML");
        let text = if html { crate::htmltext::html_to_text(&b.text) } else { b.text.clone() };
        content::Body::new(html.then_some(b.text.as_str()), text)
    };
    let (above, original) = match (n.t("NewBodyContent"), n.t("Body")) {
        (None, Some(b)) => {
            let b = given_body(b);
            (content::Above { html: b.is_html().then(String::new), text: String::new() }, b)
        }
        (new, _) => {
            // A body that is only in the Rich Text property.
            let old = if rtf { content::Body::new(o.html.as_deref(), o.text.clone().unwrap_or_default()) } else { content::Body::of(&m) };
            let new = new.map(given_body);
            let to_html = new.as_ref().map_or(old.is_html(), content::Body::is_html);
            let (mut html, mut text) = new.map_or_else(Default::default, |b| (b.fragment().unwrap_or_default(), b.text().trim_end().to_owned()));
            if n.attr("ShouldSkipForwardReplyHeader") != Some("true") {
                let (h, t) = quote_header(&o, &[], &*ctx.snapshot().await?, &ctx.tz.zone(), n.attr("TimeFormat"));
                html.push_str(&h);
                text.push_str(&format!("\r\n{}\r\n{t}", "_".repeat(if to_html { 32 } else { 40 })));
            }
            if !text.is_empty() {
                text.push_str("\r\n");
            }
            (content::Above { html: to_html.then_some(html), text }, old)
        }
    };
    let draft_raw = match &draft {
        Some((dctx, it, _)) => Some(dctx.store().item_content(it).await?),
        None => None,
    };
    let draft_message = draft_raw.as_deref().and_then(|r| parser.parse(r));
    let source = match &draft_message {
        Some(dm) => content::Source { message: dm, inline_only: false, calendar: false },
        None => content::Source { message: &m, inline_only: kind != Kind::Forward, calendar: false },
    };
    let mut nm = mime::build_head(&d);
    nm.extend_from_slice(content::thread_topic(&d.subject).as_bytes());
    nm.extend_from_slice(content::thread_headers(&raw, chrono::Utc::now()).as_bytes());
    nm.extend_from_slice(b"MIME-Version: 1.0\r\n");
    nm.extend_from_slice(&content::entity(&above, &original, &[source]));

    let result = if disp == "SaveOnly" {
        if let Some((dctx, d, _)) = &draft {
            let item = dctx.store().replace_message_content(dctx.aid(), d.id, &nm).await?;
            record_status(dctx, &item, &tctx, &orig, kind).await;
            return Ok(item_ref_xml(dctx, &item));
        }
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
        record_status(&sctx, &item, &tctx, &orig, kind).await;
        item_ref_xml(&sctx, &item)
    } else {
        let dest = match saved {
            Some(s) if disp == "SendAndSaveCopy" => Some(resolve_folder(ctx, s, need::CREATE).await?),
            _ => None,
        };
        let sent = send::submit(ctx, &nm).await?;
        if disp == "SendAndSaveCopy" {
            let (cctx, folder) = match dest {
                Some((c, f)) => (c, Some(f.id)),
                None => (ctx.own(), None),
            };
            send::save_copy(&cctx, &sent, folder).await?;
        }
        if disp != "SendAndSaveCopy" && draft.is_none() {
            send::keep_unsaved(ctx, &sent).await;
        }
        if let Some((dctx, d, _)) = &draft {
            dctx.store().purge_item(dctx.aid(), d.id).await?;
        }
        let _ = tctx.store().mark_answered(tctx.aid(), orig.id, verb_of(kind), chrono::Utc::now()).await;
        "<m:Items/>".to_owned()
    };
    Ok(result)
}

fn verb_of(kind: Kind) -> i32 {
    match kind {
        Kind::Reply => ex_store::last_verb::VERB_REPLY,
        Kind::ReplyAll => ex_store::last_verb::VERB_REPLY_ALL,
        Kind::Forward => ex_store::last_verb::VERB_FORWARD,
    }
}

/// `PidTagReplyForwardStatus` (PT_UNICODE): "verb,icon,id of the original", set on the draft of an answer.
const REPLY_FORWARD_STATUS: u32 = 0x7C0B_001F;

async fn record_status(dctx: &Ctx, draft: &Item, octx: &Ctx, orig: &Item, kind: Kind) {
    record_verb(dctx, draft, octx, orig, verb_of(kind), if kind == Kind::Forward { 262 } else { 261 }).await;
}

/// [`record_status`] for any verb: a voting response records its option number (1 or 2) as `LastAction`.
pub(super) async fn record_verb(dctx: &Ctx, draft: &Item, octx: &Ctx, orig: &Item, verb: i32, icon: i32) {
    let text = format!("{},{},{}", verb, icon, crate::ids::item_id(&octx.ids, orig));
    let mut value: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    value.extend_from_slice(&[0, 0]);
    let _ = dctx.store().set_item_overlay(dctx.aid(), draft.id, &[ex_store::PropBlob { tag: REPLY_FORWARD_STATUS, value }], &[]).await;
    send::mark_originated(dctx, draft.id, false).await;
}

/// An original that is gone is ignored.
pub async fn apply_status(ctx: &Ctx, draft: &Item) {
    if let Some(a) = take_status(ctx, draft).await {
        let _ = ctx.store().mark_answered(a.account, a.item, a.verb, chrono::Utc::now()).await;
    }
}

/// The original a draft's reply/forward status names (the status is removed from the draft). A held message
/// (deferred delivery) carries this to the time it goes out, as `MessageItem.Send` marks the original then.
pub async fn take_status(ctx: &Ctx, draft: &Item) -> Option<ex_smtp::deferred::Answers> {
    let overlay = ctx.store().item_overlay(ctx.aid(), draft.id).await.ok()?;
    let p = overlay.iter().find(|p| p.tag == REPLY_FORWARD_STATUS)?;
    let units: Vec<u16> = p.value.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|u| *u != 0).collect();
    let text = String::from_utf16_lossy(&units);
    let mut parts = text.splitn(3, ',');
    let found = match (parts.next().and_then(|v| v.parse::<i32>().ok()), parts.next(), parts.next()) {
        (Some(verb), Some(_icon), Some(id)) if verb >= 0 => match resolve_item_id(ctx, id, None, need::READ).await {
            Ok((octx, orig, _)) if render::kind_of(&orig.item_class) == render::ItemKind::Message => Some(ex_smtp::deferred::Answers { account: octx.aid(), item: orig.id, verb }),
            _ => None,
        },
        _ => None,
    };
    let _ = ctx.store().set_item_overlay(ctx.aid(), draft.id, &[], &[(REPLY_FORWARD_STATUS >> 16) as u16]).await;
    found
}

