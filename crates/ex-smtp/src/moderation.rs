//! Message moderation: a message to a moderated recipient is held, the moderators get an approval request, their
//! decision releases it or rejects it, and an undecided request expires.
//!
//! Exchange keeps the held message as an initiation item in the arbitration mailbox and lets the Approval Processing
//! Agent, the Approval Assistant and the Approval Submitter Agent act on it. exmail has no system mailboxes: the
//! item is a file pair under `<data_dir>/moderation/` (`<id>.json` the state, `<id>.eml` the original message), and
//! this module does what those three agents do (see `analysis/96-moderation-trace.md`).

use crate::delivery::{self, Inbound, MsgType, Rcpt, Vote};
use crate::mime;
use ex_directory::moderation::{Moderated, Notifications};
use ex_directory::Snapshot;
use ex_http::AppState;
use ex_store::{FolderRole, MessageUpdate, PropBlob};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const REQUEST_CLASS: &str = "IPM.Note.Microsoft.Approval.Request";
pub const RECALL_CLASS: &str = "IPM.Note.Microsoft.Approval.Request.Recall";
pub const REJECT_CLASS: &str = "IPM.Note.Microsoft.Approval.Reply.Reject";
pub const REPLY_CLASS: &str = "IPM.Note.Microsoft.Approval.Reply";
/// The arbitration mailbox of the organization (`SystemMailbox{1f05a927-...}`, display name from `Strings.ArbitrationMailboxDefaultDisplayName`).
pub const ARBITRATION_LOCAL: &str = "SystemMailbox{1f05a927-0000-4000-8000-000000000001}";
pub const ARBITRATION_NAME: &str = "Microsoft Exchange Approval Assistant";
/// Header the approval agents copy onto every message they send (`ApprovalInitiation`, `MemorySubmissionItem`).
pub const LOOP_HEADER: &str = "X-MS-Exchange-Moderation-Loop";
/// `SmtpResponse.ModerationLoop`: the recipient fails and no report is requested.
pub const LOOP: &str = "550 5.2.0 Resolver.MT.ModerationLoop; Loop in approval process";
/// The retention of the default `ModeratedRecipients` policy tag (days), clamped to 2..=30.
const EXPIRY_DAYS: i64 = 2;
/// Pending items kept at most (a flood of mail to a moderated group must not fill the disk).
const MAX_PENDING: usize = 10_000;
/// The original message kept at most (the transport's message size limit is smaller).
const MAX_RECIPIENTS_LISTED: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    /// `ApprovalStatus.Unhandled`.
    Unhandled,
    Approved,
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pending {
    pub id: String,
    /// The P1 sender (`Approval-Requestor`); empty for a null sender.
    pub requestor: String,
    /// The moderated recipient (address the message was reached under).
    pub recipient: String,
    /// The recipients a transport rule held the message for (all of them go in one initiation); empty for a
    /// moderated recipient.
    #[serde(default)]
    pub recipients: Vec<String>,
    pub moderators: Vec<String>,
    /// `Moderation-Data` bit 1: the sender is told about the outcome.
    pub notify: bool,
    pub subject: String,
    /// `Message-Id` of the approval request (`<guid-0@domain>`).
    pub request_id: String,
    pub created: i64,
    pub expires: i64,
    pub status: Status,
    pub decision_maker: Option<String>,
    pub decision_time: Option<i64>,
    pub comments: Option<String>,
    /// The decision was acted on (`ApprovalStatus.Succeeded`).
    #[serde(default)]
    pub done: bool,
    /// `PidTagReportTag` of the initiation and of every approval request (`VotingInfo.MessageCorrelationBlob`, a GUID).
    #[serde(default)]
    pub correlation: Vec<u8>,
    /// Message-Id of the initiation: the second last id of the References of a moderator's NDR or out-of-office reply.
    #[serde(default)]
    pub init_id: String,
    /// The first `reference` of the `INITMESSAGECREATED` row: the Message-Id the decision is logged under.
    #[serde(default)]
    pub log_id: String,
    /// `ApprovalDecisionMakersNdred`: moderators whose mailbox returned a report, and who answered out of office.
    #[serde(default)]
    pub ndred: u32,
    #[serde(default)]
    pub oofed: u32,
    /// `ApprovalStatus.Ndred` / `Oofed`: every moderator is unreachable (`true` = only reports, no out-of-office).
    #[serde(default)]
    pub ndr_oof: Option<bool>,
    /// `ApprovalStatus.OofOrNdrHandled`: the sender was told.
    #[serde(default)]
    pub ndr_oof_handled: bool,
    /// The held message originates here (`delivery::originates`). The release goes out as the transport's own message whoever
    /// sent it, so this is what tells the two apart. An item held before this field existed counts as outside mail.
    #[serde(default)]
    pub own: bool,
    /// The sender gets no notice and, after the release, no report ([`crate::dsn::Envelope::no_reports`]).
    #[serde(default)]
    pub no_reports: bool,
}

impl Pending {
    /// The envelope recipients the message is held for.
    pub fn rcpts(&self) -> Vec<String> {
        if self.recipients.is_empty() { vec![self.recipient.clone()] } else { self.recipients.clone() }
    }
}

/// The display names of what the message is held for, as the notices list them.
fn shown(snap: &Snapshot, p: &Pending) -> Vec<String> {
    p.rcpts().iter().map(|a| display_of(snap, a).unwrap_or_else(|| a.clone())).collect()
}

fn dir(state: &AppState) -> PathBuf {
    state.config.data_dir.join("moderation")
}

fn domain(state: &AppState) -> String {
    state.default_domain().unwrap_or_else(|| state.config.hostname.clone())
}

pub fn arbitration_address(state: &AppState) -> String {
    format!("{ARBITRATION_LOCAL}@{}", domain(state))
}

/// Is the address the arbitration mailbox (`ApprovalInitiation.IsArbitrationMailbox`)?
pub fn is_arbitration(state: &AppState, addr: &str) -> bool {
    addr.eq_ignore_ascii_case(&arbitration_address(state))
}

fn save(state: &AppState, p: &Pending, eml: Option<&[u8]>) -> std::io::Result<()> {
    let d = dir(state);
    std::fs::create_dir_all(&d)?;
    if let Some(e) = eml {
        std::fs::write(d.join(format!("{}.eml", p.id)), e)?;
    }
    let tmp = d.join(format!("{}.tmp", p.id));
    std::fs::write(&tmp, serde_json::to_vec(p).unwrap_or_default())?;
    std::fs::rename(tmp, d.join(format!("{}.json", p.id)))
}

pub fn load_all(state: &AppState) -> Vec<Pending> {
    let Ok(rd) = std::fs::read_dir(dir(state)) else { return vec![] };
    rd.flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| std::fs::read(e.path()).ok())
        .filter_map(|b| serde_json::from_slice::<Pending>(&b).ok())
        .collect()
}

fn original(state: &AppState, id: &str) -> Option<Vec<u8>> {
    // The id is ours (a GUID): never a path from the network.
    if !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return None;
    }
    std::fs::read(dir(state).join(format!("{id}.eml"))).ok()
}

fn remove(state: &AppState, id: &str) {
    for ext in ["json", "eml"] {
        let _ = std::fs::remove_file(dir(state).join(format!("{id}.{ext}")));
    }
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// `DsnHumanReadableWriter.GetRecipientString`: up to 5 joined, else up to 40 (all when 50 or fewer) and "{n} more".
fn recipient_string(list: &[String]) -> String {
    if list.len() <= MAX_RECIPIENTS_LISTED {
        return list.join("; ");
    }
    let n = if list.len() <= 50 { list.len() } else { 40 };
    let mut s = list[..n].join("; ");
    if n < list.len() {
        s.push_str(&format!("; {} more. To see the full list of recipients, open the original message.", list.len() - n));
    }
    s
}

/// The HTML body of the notices (`DsnHumanReadableWriter.WriteHtmlModerationBody`).
fn html_body(top: &str, details: &[String], final_text: &str) -> String {
    let mut s = String::from("<html>\r\n<Head></head>\r\n<body>\r\n<p><b><font color=\"#000066\" size=\"3\" face=\"Arial\">");
    s.push_str(&esc(top));
    s.push_str("</font></b></p>\r\n<font color=\"#000000\" size=\"2\" face=\"Tahoma\">");
    for d in details {
        s.push_str(&format!("<p>{d}</p>\r\n"));
    }
    if !final_text.is_empty() {
        s.push_str(&format!("<HR/><font color=\"#808080\" size=\"1\" face=\"Arial\">{}</font>\r\n", esc(final_text)));
    }
    s.push_str("</font>\r\n</body>\r\n</html>\r\n");
    s
}

fn b64_lines(data: &[u8]) -> String {
    use base64::Engine;
    let e = base64::engine::general_purpose::STANDARD.encode(data);
    e.as_bytes().chunks(76).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join("\r\n")
}

struct Note<'a> {
    from: &'a str,
    from_name: Option<&'a str>,
    sender: Option<&'a str>,
    reply_to: Option<&'a str>,
    to: &'a [String],
    cc: &'a [String],
    subject: &'a str,
    message_id: &'a str,
    in_reply_to: Option<&'a str>,
    html: &'a str,
    /// An attached message (the original) and the display name of the attachment.
    attached: Option<(&'a [u8], &'a str)>,
}

fn build(state: &AppState, n: &Note<'_>) -> Vec<u8> {
    let boundary = format!("_{}_", uuid::Uuid::new_v4().simple());
    let mut m = String::new();
    m.push_str(&format!("From: {}\r\n", match n.from_name {
        Some(name) => format!("\"{}\" <{}>", name.replace(['"', '\\', '\r', '\n'], ""), n.from),
        None => n.from.to_owned(),
    }));
    if let Some(s) = n.sender {
        m.push_str(&format!("Sender: {s}\r\n"));
    }
    if let Some(r) = n.reply_to {
        m.push_str(&format!("Reply-To: {r}\r\n"));
    }
    m.push_str(&format!("To: {}\r\n", n.to.join(", ")));
    if !n.cc.is_empty() {
        m.push_str(&format!("Cc: {}\r\n", n.cc.join(", ")));
    }
    // A subject is one line (header injection: the original subject is client input).
    let subject: String = n.subject.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    m.push_str(&format!("Subject: {}\r\n", encode_word(&subject)));
    m.push_str(&format!("Message-ID: {}\r\nDate: {}\r\n", n.message_id, delivery::rfc2822_now()));
    if let Some(r) = n.in_reply_to {
        m.push_str(&format!("In-Reply-To: {r}\r\nReferences: {r}\r\n"));
    }
    m.push_str(&format!("{LOOP_HEADER}: {}\r\n", arbitration_address(state)));
    m.push_str("X-MS-Exchange-Organization-SCL: -1\r\nMIME-Version: 1.0\r\n");
    let html = b64_lines(n.html.as_bytes());
    match n.attached {
        None => {
            m.push_str(&format!("Content-Type: text/html; charset=\"utf-8\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{html}\r\n"));
            m.into_bytes()
        }
        Some((att, name)) => {
            m.push_str(&format!("Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n"));
            m.push_str(&format!("Content-Type: text/html; charset=\"utf-8\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{html}\r\n--{boundary}\r\n"));
            m.push_str(&format!(
                "Content-Type: message/rfc822\r\nContent-Disposition: attachment; filename=\"{}.eml\"\r\n\r\n",
                name.chars().filter(|c| c.is_ascii_alphanumeric() || *c == ' ').collect::<String>().trim()
            ));
            let mut out = m.into_bytes();
            out.extend_from_slice(att);
            out.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
            out
        }
    }
}

fn encode_word(s: &str) -> String {
    if s.is_ascii() {
        s.to_owned()
    } else {
        use base64::Engine;
        format!("=?utf-8?B?{}?=", base64::engine::general_purpose::STANDARD.encode(s.as_bytes()))
    }
}

/// The system sender of the notices: the transport itself, authenticated and internal.
fn system_inbound(state: &AppState, approved: Vec<String>, journal: bool) -> Inbound {
    let loopback = Some(std::net::IpAddr::from([127, 0, 0, 1]));
    Inbound {
        helo: state.config.hostname.clone(),
        peer: loopback,
        local: loopback,
        tls: None,
        auth_as: Some(arbitration_address(state)),
        stamps: String::new(),
        refused: vec![],
        quarantine: false,
        dsn: crate::dsn::Envelope::new(crate::dsn::Ret::Default, None, &state.config.hostname),
        arrived: Some(std::time::Instant::now()),
        client_proxied: false,
        store_submit: false,
        submission_hop: false,
        system: true,
        rule_history: vec![],
        forwarding: delivery::Forwarding {
            rules_executed: true,
            journal: crate::journal::State { skip: !journal, ..Default::default() },
            state: ex_directory::MessageState { approved, ..Default::default() },
            ..Default::default()
        },
    }
}

/// What the approval request of a moderator carries for the voting buttons.
struct Voting<'a> {
    /// `ApprovalAllowedAction.ApproveRejectCommentOnReject` (notifications on) or `ApproveReject`.
    comment_on_reject: bool,
    correlation: &'a [u8],
}

/// Puts a message of an approval class in the Inbox of every addressee: a mailbox directly (the class is set on the
/// stored item), anyone else through the transport.
async fn post(state: &AppState, snap: &Snapshot, to: &[String], raw: &[u8], class: &str, voting: Option<&Voting<'_>>, own: bool) {
    for addr in to {
        match snap.account_for_address(addr) {
            Some(id) => {
                let stored = delivery::deliver_item(state, id, FolderRole::Inbox, raw).await;
                match stored {
                    Ok(item) => {
                        let overlay_set = match voting {
                            Some(v) => voting_props(state, id, v).await,
                            None => vec![],
                        };
                        let up = MessageUpdate { item_class: Some(class.to_owned()), overlay_set, ..Default::default() };
                        if let Err(e) = state.store.update_message(id, item.id, up).await {
                            tracing::warn!(error = %e, "setting the class of an approval message failed");
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, recipient = %addr, "delivering an approval message failed"),
                }
            }
            None => {
                let mut inb = system_inbound(state, vec![], false);
                // The notices are from the arbitration mailbox; an approval request is from whoever sent the held message.
                inb.forwarding.own = own;
                if let Err(e) = Box::pin(delivery::deliver(state, &inb, &arbitration_address(state), None, &[Rcpt::new(addr)], raw)).await {
                    tracing::warn!(error = %e, recipient = %addr, "sending an approval message failed");
                }
            }
        }
    }
}

/// The `VotingInfo` blob (`PidLidVerbStream`): the four default verbs and the Approve and Reject buttons.
fn verb_stream(comment_on_reject: bool) -> Vec<u8> {
    struct Opt {
        copy_like: i32,
        name: &'static str,
        class: &'static str,
        form: &'static str,
        prefix: &'static str,
        reply_style: i32,
        send_prompt: i32,
        verb_id: i32,
        position: i32,
    }
    // PropertyCopyLike: Reply 0, ReplyAll 1, Forward 2, ReplyToFolder 3, VotingButton 4. ReplyStyle Embed | Indent = 5.
    // SendPrompt: None 0, Send 1, VotingOption 2 (the button asks for comments).
    let opts = [
        Opt { copy_like: 0, name: "Reply", class: "IPM.Note", form: "Message", prefix: "RE", reply_style: 5, send_prompt: 0, verb_id: 102, position: 2 },
        Opt { copy_like: 1, name: "Reply to All", class: "IPM.Note", form: "Message", prefix: "RE", reply_style: 5, send_prompt: 0, verb_id: 103, position: 3 },
        Opt { copy_like: 2, name: "Forward", class: "IPM.Note", form: "Message", prefix: "FW", reply_style: 5, send_prompt: 0, verb_id: 104, position: 4 },
        Opt { copy_like: 3, name: "Reply to Folder", class: "IPM.Post", form: "Post", prefix: "", reply_style: 5, send_prompt: 0, verb_id: 108, position: 8 },
        Opt { copy_like: 4, name: "Approve", class: "IPM.Note", form: "", prefix: "Approve", reply_style: 0, send_prompt: 1, verb_id: 1, position: -1 },
        Opt { copy_like: 4, name: "Reject", class: "IPM.Note", form: "", prefix: "Reject", reply_style: 0, send_prompt: if comment_on_reject { 2 } else { 1 }, verb_id: 2, position: -1 },
    ];
    fn ascii(out: &mut Vec<u8>, s: &str) {
        if s.len() >= 255 {
            out.push(255);
            out.extend_from_slice(&(s.len() as u16).to_le_bytes());
        } else {
            out.push(s.len() as u8);
        }
        out.extend_from_slice(s.as_bytes());
    }
    fn wide(out: &mut Vec<u8>, s: &str) {
        let units: Vec<u16> = s.encode_utf16().collect();
        if units.len() >= 255 {
            out.push(255);
            out.extend_from_slice(&(units.len() as u16).to_le_bytes());
        } else {
            out.push(units.len() as u8);
        }
        for u in units {
            out.extend_from_slice(&u.to_le_bytes());
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(&258u16.to_le_bytes());
    out.extend_from_slice(&(opts.len() as i32).to_le_bytes());
    for o in &opts {
        out.extend_from_slice(&o.copy_like.to_le_bytes());
        ascii(&mut out, o.name);
        ascii(&mut out, o.class);
        ascii(&mut out, o.form);
        ascii(&mut out, o.prefix);
        out.extend_from_slice(&o.reply_style.to_le_bytes());
        ascii(&mut out, "");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&o.send_prompt.to_le_bytes());
        out.extend_from_slice(&2i32.to_le_bytes());
        out.extend_from_slice(&o.verb_id.to_le_bytes());
        out.extend_from_slice(&o.position.to_le_bytes());
    }
    out.extend_from_slice(&260u16.to_le_bytes());
    for o in &opts {
        wide(&mut out, o.name);
        wide(&mut out, o.prefix);
    }
    out
}

/// The overlay properties `VotingInfo.AddOption` and `MessageCorrelationBlob` stamp, with the named ids of this mailbox.
async fn voting_props(state: &AppState, account: i64, v: &Voting<'_>) -> Vec<PropBlob> {
    use ex_rules::props::{PropValue, Style};
    use ex_rules::wire::Writer;
    let blob = |tag: u32, val: PropValue| {
        let mut w = Writer::new();
        val.write(&mut w, Style::Nspi);
        PropBlob { tag, value: w.into_vec() }
    };
    let mut out = vec![
        // PidTagReplyRequested, PidTagResponseRequested, PidTagReportTag, PidTagMessageLocaleId (en-US).
        blob(0x0C17_000B, PropValue::Bool(true)),
        blob(0x0063_000B, PropValue::Bool(true)),
        blob(0x0031_0102, PropValue::Binary(v.correlation.to_vec())),
        blob(0x3FF1_0003, PropValue::I32(1033)),
    ];
    // PidLidVerbStream (PSETID_Common 0x8520).
    let key = ex_store::NamedPropKey::Lid { guid: uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046), lid: 0x8520 };
    match state.store.named_property_ids(account, &[key], true).await {
        Ok(ids) => {
            if let Some(Some(id)) = ids.first() {
                out.push(blob(u32::from(*id) << 16 | 0x0102, PropValue::Binary(verb_stream(v.comment_on_reject))));
            }
        }
        Err(e) => tracing::warn!(error = %e, "allocating the verb stream property failed"),
    }
    out
}

/// Why the recipient was not held: the response the sender's report carries.
pub const NO_MODERATORS: &str = "550 5.2.0 Resolver.MT.NoModeratorAddresses; No moderator addresses for approval process";
pub const INIT_FAILED: &str = "554 5.6.0 Resolver.MT.CannotStartModeration; recipient needs moderation, but moderation initiation failed due to content";

/// `RestrictedItem.ModerateRecipient`: starts the approval of one moderated recipient. `Err` is the response of the
/// recipient's failure (the sender gets a report); `Ok` is `250 2.1.5 Resolver.MT.StartModeration`.
pub async fn start(state: &AppState, snap: &Snapshot, m: &Moderated, sender: &str, raw: &[u8], own: bool, no_reports: bool) -> Result<(), &'static str> {
    let internal = state.accepted_domains().is_internal(delivery::domain_of(sender));
    let mut notify = m.notifications == Notifications::Always || (m.notifications == Notifications::Internal && internal);
    if notify && mime::header_value(raw, "x-auto-response-suppress").is_some_and(|v| !v.trim().is_empty()) {
        notify = false;
    }
    hold(state, snap, &m.moderators, vec![m.address.clone()], notify, sender, raw, own, no_reports).await
}

/// `ModerateMessageByUser.OnExecute` -> `ApprovalInitiation.CreateAndSubmitApprovalInitiationForTransportRules`: holds
/// the message for all `rcpts` (the recipients the rule matched); the moderators are the rule's, or the sender's manager.
/// `Ok` also covers a loop (`ModerationLoop` gives the empty response: the message is dropped quietly).
#[allow(clippy::too_many_arguments)]
pub async fn start_rule(state: &AppState, snap: &Snapshot, moderators: &[String], rcpts: Vec<String>, sender: &str, raw: &[u8], own: bool, no_reports: bool) -> Result<(), &'static str> {
    match hold(state, snap, moderators, rcpts, true, sender, raw, own, no_reports).await {
        Err(LOOP) => Ok(()),
        r => r,
    }
}

/// `ApprovalInitiation.PopulateAndSubmitApprovalInitiation` and the initiation's processing: the pending item and the
/// approval requests.
#[allow(clippy::too_many_arguments)]
async fn hold(state: &AppState, snap: &Snapshot, moderators: &[String], rcpts: Vec<String>, notify: bool, sender: &str, raw: &[u8], own: bool, no_reports: bool) -> Result<(), &'static str> {
    // Any `X-MS-Exchange-Moderation-Loop` header
    // (`ModXLoopMaximumCount` = 1) or the arbitration address in it is a loop, checked before anything else is built.
    if !mime::header_values(raw, LOOP_HEADER).is_empty() {
        return Err(LOOP);
    }
    if moderators.is_empty() {
        return Err(NO_MODERATORS);
    }
    if load_all(state).len() >= MAX_PENDING {
        return Err(INIT_FAILED);
    }
    let id = uuid::Uuid::new_v4().to_string();
    let dom = domain(state);
    let now = chrono::Utc::now().timestamp();
    let subject = mime::header_value(raw, "subject").unwrap_or_default();
    let ids = crate::track::current(raw);
    let p = Pending {
        log_id: format!("{}~approval", ids.internal),
        id: id.clone(),
        requestor: sender.to_owned(),
        recipient: rcpts.first().cloned().unwrap_or_default(),
        recipients: if rcpts.len() > 1 { rcpts } else { vec![] },
        moderators: moderators.to_vec(),
        notify,
        subject: subject.clone(),
        request_id: format!("<{}-0@{dom}>", uuid::Uuid::new_v4()),
        created: now,
        expires: now + EXPIRY_DAYS * 86_400,
        status: Status::Unhandled,
        decision_maker: None,
        decision_time: None,
        comments: None,
        done: false,
        correlation: uuid::Uuid::new_v4().as_bytes().to_vec(),
        init_id: format!("<{}@{dom}>", uuid::Uuid::new_v4()),
        ndred: 0,
        oofed: 0,
        ndr_oof: None,
        ndr_oof_handled: false,
        own,
        no_reports,
    };
    save(state, &p, Some(raw)).map_err(|_| INIT_FAILED)?;
    let held = if p.recipients.is_empty() { vec![p.recipient.clone()] } else { p.recipients.clone() };
    crate::track::moderation_started(state, &ids, raw, sender, &arbitration_address(state), &p.log_id, &p.init_id, &held);
    send_request(state, snap, &p, raw).await;
    Ok(())
}

fn display_of(snap: &Snapshot, addr: &str) -> Option<String> {
    match snap.resolve(addr)? {
        ex_directory::Recipient::Mailbox(a) => Some(a.display_name),
        ex_directory::Recipient::Group(g) => Some(g.display_name),
        ex_directory::Recipient::Contact { display_name, .. } => Some(display_name),
        ex_directory::Recipient::PublicFolder { .. } => None,
    }
    .filter(|n| !n.trim().is_empty())
}

/// `InitiationProcessor.SendApprovalRequest` and `ModerationApprovalRequestWriter`: the request each moderator reads.
async fn send_request(state: &AppState, snap: &Snapshot, p: &Pending, raw: &[u8]) {
    let arb = arbitration_address(state);
    let sender_name = display_of(snap, &p.requestor).unwrap_or_else(|| p.requestor.clone());
    let to_line = mime::header_values(raw, "to").iter().flat_map(|v| mime::addresses_in(v)).collect::<Vec<_>>();
    let cc_line = mime::header_values(raw, "cc").iter().flat_map(|v| mime::addresses_in(v)).collect::<Vec<_>>();
    let name_of = |a: &String| display_of(snap, a).unwrap_or_else(|| a.clone());
    let to_names = to_line.iter().map(name_of).collect::<Vec<_>>();
    let cc_names = cc_line.iter().map(name_of).collect::<Vec<_>>();
    let mut details = vec![
        format!("{} has asked you to approve the attached message for delivery to:", esc(&sender_name)),
        esc(&recipient_string(&shown(snap, p))),
        "<br>".to_owned(),
    ];
    // The preview (the original has no inline attachments in this simple form): headers and the text of the body.
    details.push("<HR>".into());
    details.push("A preview of the message is below. To view the complete message, open the attachment.".into());
    details.push("<HR>".into());
    details.push(format!("<b>From:</b> {}", esc(&sender_name)));
    details.push(format!("<b>To:</b> {}", esc(&recipient_string(&to_names))));
    if !cc_names.is_empty() {
        details.push(format!("<b>Cc:</b> {}", esc(&recipient_string(&cc_names))));
    }
    details.push(format!("<b>Subject:</b> {}", esc(&p.subject)));
    details.push("<br>".into());
    if let Some(text) = preview_text(raw) {
        details.push(esc(&text).replace('\n', "<br>\r\n"));
    }
    let html = html_body("Your decision is requested.", &details, "");
    let mut subject = String::from("Approval requested:");
    subject.push_str(&p.subject);
    let msg = build(
        state,
        &Note {
            from: &p.requestor,
            from_name: Some(&sender_name),
            sender: Some(&arb),
            reply_to: Some(&arb),
            to: &p.moderators,
            cc: &[],
            subject: &subject,
            message_id: &p.request_id,
            in_reply_to: None,
            html: &html,
            attached: Some((raw, &p.subject)),
        },
    );
    // The initiation's References (the original's
    // Message-Id) and the initiation's own Message-Id; an NDR or out-of-office reply ends with this and the request id.
    let refs = [mime::header_value(raw, "message-id").map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()), Some(p.init_id.clone())].into_iter().flatten().collect::<Vec<_>>().join(" ");
    let msg = [format!("References: {refs}\r\n").into_bytes(), msg].concat();
    // From is the requestor (`TransportMailItemHandler`); an empty requestor falls back to the arbitration mailbox.
    let msg = if p.requestor.is_empty() { String::from_utf8_lossy(&msg).replacen("From: <>", &format!("From: {arb}"), 1).into_bytes() } else { msg };
    post(state, snap, &p.moderators, &msg, REQUEST_CLASS, Some(&Voting { comment_on_reject: p.notify, correlation: &p.correlation }), p.own || p.requestor.is_empty()).await;
}

/// The first lines of the original's text for the preview (bounded: the original is client input).
fn preview_text(raw: &[u8]) -> Option<String> {
    let m = mail_parser::MessageParser::default().parse(raw)?;
    let t = m.body_text(0)?;
    let s: String = t.chars().take(2000).collect();
    (!s.trim().is_empty()).then_some(s)
}

/// What a message to the arbitration mailbox is, and what the agent says.
pub enum Verdict {
    /// Decision recorded (`APPROVAL.DecisionMarked`) or a conflict that was told to the moderator: the message is
    /// consumed, the sender's report says nothing.
    Consumed,
    /// The message is refused: the response of the failure.
    Refused(&'static str),
}

pub const UNAUTHORIZED: &str = "550 5.7.126 APPROVAL.NotAuthorized; Your message wasn't approved for delivery to this recipient";
pub const INVALID: &str = "550 5.7.106 APPROVAL.InvalidContent; Invalid content.";

/// What reached the arbitration mailbox besides the MIME: the voting properties of a MAPI submission, and the message
/// type the transport knows (a report it generated, an out-of-office reply a mailbox rule made).
pub struct Incoming<'a> {
    pub vote: Option<&'a Vote>,
    pub msg_type: Option<MsgType>,
}

/// The longest correlation blob (`VotingInfo.MessageCorrelationBlob`).
const MAX_CORRELATION: usize = 250;

/// `ApprovalEngine.ProcessMessage` for a message to the arbitration mailbox from `sender`: not internal mail is invalid
/// (`MultilevelAuth.IsInternalMail`), then a decision (`DecisionHandler`), then a report or out-of-office reply
/// (`NdrOofHandler`), anything else is invalid.
pub async fn decision(state: &AppState, snap: &Snapshot, sender: &str, internal: bool, incoming: &Incoming<'_>, raw: &[u8]) -> Verdict {
    if !internal {
        return Verdict::Refused(INVALID);
    }
    // DecisionHandler.IsDecision: the message has a voting response (`VotingInfo.Response`). There is no other way to
    // vote in not the subject, not the reply headers.
    // Over MAPI the properties travel next to the MIME; any other client's reply carries them in a TNEF part
    // (`InboundMimeConverter.PromoteTnef`: legacy TNEF promotes `PidLidVerbResponse` and `PidTagReportTag` too).
    let from_tnef;
    let vote = match incoming.vote.filter(|v| !v.response.is_empty()) {
        Some(v) => Some(v),
        None => {
            from_tnef = crate::tnef::vote_of_mime(raw);
            from_tnef.as_ref()
        }
    };
    if let Some(vote) = vote {
        return process_vote(state, snap, sender, vote, raw).await;
    }
    // NdrOofHandler.IsNdrOrOof: a negative report or an out-of-office reply (`IPM.Note.Rules.OofTemplate.Microsoft`).
    let oof = incoming.msg_type == Some(MsgType::InternalOof);
    let ndr = incoming.msg_type == Some(MsgType::Ndr);
    if ndr || oof {
        process_ndr_oof(state, snap, raw, if ndr { count_report_recipients(raw) } else { 1 }, oof).await;
        return Verdict::Consumed;
    }
    Verdict::Refused(INVALID)
}

/// `DecisionHandler.Process`.
async fn process_vote(state: &AppState, snap: &Snapshot, sender: &str, vote: &Vote, raw: &[u8]) -> Verdict {
    // GetCorrelatedItem: the initiation whose report tag equals the reply's (none: the decision does not apply).
    let found = if vote.report_tag.is_empty() || vote.report_tag.len() > MAX_CORRELATION {
        None
    } else {
        load_all(state).into_iter().find(|p| p.correlation == vote.report_tag)
    };
    let Some(mut p) = found else {
        // InitiationNotFoundForDecision: the moderator is told the decision does not apply.
        notify_conflict(state, snap, sender, raw, None).await;
        return Verdict::Consumed;
    };
    // `ApproveTextList.Contains(Response)`: any other text rejects.
    let approve = vote.response == "Approve";
    // ApprovalProcessor.IsValidDecision: the moderator's address (or one of the mailbox's addresses) is on the list.
    let mut mine: Vec<String> = vec![sender.to_owned()];
    if let Some(id) = snap.account_for_address(sender) && let Some(a) = snap.account(id) {
        mine.push(a.address.clone());
        mine.extend(a.aliases.iter().cloned());
    }
    let who = p.moderators.iter().find(|m| mine.iter().any(|x| x.eq_ignore_ascii_case(m))).cloned();
    let Some(who) = who else { return Verdict::Refused(UNAUTHORIZED) };
    // CheckForExistingDecision: the same decision (by the same or another moderator) is marked without a notice;
    // a different one is told to the moderator.
    if p.status != Status::Unhandled {
        if matches!((p.status, approve), (Status::Approved, true) | (Status::Rejected, false)) {
            return Verdict::Consumed;
        }
        notify_conflict(state, snap, sender, raw, Some(&p)).await;
        return Verdict::Consumed;
    }
    p.status = if approve { Status::Approved } else { Status::Rejected };
    p.decision_maker = Some(who);
    p.decision_time = Some(chrono::Utc::now().timestamp());
    p.comments = comment_of(raw);
    if save(state, &p, None).is_err() {
        return Verdict::Refused(INVALID);
    }
    // ApprovalAssistant: the status change is acted on.
    act(state, snap, p).await;
    Verdict::Consumed
}

/// The recipients a negative report names (`NdrOofHandler.GetNdrOrOofCountInMessage`: the recipient count of the report).
fn count_report_recipients(raw: &[u8]) -> u32 {
    let (end, _) = mime::header_block(raw);
    let body = String::from_utf8_lossy(&raw[end.min(raw.len())..raw.len().min(end + 1_000_000)]).into_owned();
    let n = body.lines().filter(|l| l.len() >= 16 && l[..16].eq_ignore_ascii_case("Final-Recipient:")).count();
    u32::try_from(n.clamp(1, 1000)).unwrap_or(1)
}

/// `NdrOofHandler.Process` and `ApprovalAssistant` (`OnAllDecisionMakersNdred` / `OnAllDecisionMakersOof`).
async fn process_ndr_oof(state: &AppState, snap: &Snapshot, raw: &[u8], count: u32, oof: bool) {
    // TryGetInitiationAndApprovalRequestMessageId: References ends with `<initiation id> <request id>`.
    let refs: Vec<String> = mime::header_values(raw, "references").iter().flat_map(|v| v.split([',', ' ']).filter(|t| !t.is_empty()).map(str::to_owned).collect::<Vec<_>>()).collect();
    if refs.len() < 2 {
        return;
    }
    let init = &refs[refs.len() - 2];
    let Some(mut p) = load_all(state).into_iter().find(|p| p.init_id.eq_ignore_ascii_case(init)) else { return };
    // WriteToInitiationMessage: a decision (Approved or Rejected) makes the report moot.
    if p.status != Status::Unhandled {
        return;
    }
    if oof {
        p.oofed = p.oofed.saturating_add(count);
    } else {
        p.ndred = p.ndred.saturating_add(count);
    }
    // Every moderator unreachable: Ndred when none is only away, else Oofed.
    if p.ndr_oof.is_none() && (p.oofed + p.ndred) as usize == p.moderators.len() {
        p.ndr_oof = Some(p.oofed == 0);
    }
    if p.ndr_oof.is_some() && !p.ndr_oof_handled {
        p.ndr_oof_handled = true;
        let _ = save(state, &p, None);
        send_unreachable_notice(state, snap, &p).await;
    } else {
        let _ = save(state, &p, None);
    }
}

/// Instead of a notice that the message was not delivered, for a sender who is probably forged: the log and the tracking log.
fn unreported(state: &AppState, p: &Pending, raw: &[u8], why: &str) {
    let failed: Vec<(String, String)> = p.rcpts().into_iter().map(|r| (r, format!("550 5.7.1 {why}"))).collect();
    tracing::info!(sender = %p.requestor, recipients = ?p.rcpts(), why, "no notice to the sender, because the message failed DMARC");
    crate::track::failed(state, &crate::track::current(raw), raw, "ROUTING", &p.requestor, &failed);
}

/// `ModeratedDLApplication.SendExpiryNdrOofNotification` for `ModeratorsNdrNotification` / `ModeratorsOofNotification`.
async fn send_unreachable_notice(state: &AppState, snap: &Snapshot, p: &Pending) {
    // ShouldSendNotification and a valid original sender.
    if !p.notify || p.requestor.is_empty() {
        return;
    }
    if p.no_reports {
        return tracing::info!(sender = %p.requestor, recipients = ?p.rcpts(), "moderators cannot be reached; no notice to the sender, because the message failed DMARC");
    }
    let Some(ndr_only) = p.ndr_oof else { return };
    let (prefix, top) = if ndr_only {
        ("Moderators cannot be reached: ", "Your message won't be delivered to the following recipients because moderators can't be reached.")
    } else {
        ("Moderators are Away:  ", "Your message may be delayed for the following recipients because moderators are not available or are away for an extended period.")
    };
    let html = html_body(top, &[esc(&recipient_string(&shown(snap, p))), format!("Subject: {}", esc(&p.subject))], "");
    let arb = arbitration_address(state);
    let msg = build(state, &Note { from: &arb, from_name: Some(ARBITRATION_NAME), sender: None, reply_to: None, to: std::slice::from_ref(&p.requestor), cc: &[], subject: &format!("{prefix}{}", p.subject), message_id: &format!("<{}@{}>", uuid::Uuid::new_v4(), domain(state)), in_reply_to: None, html: &html, attached: None });
    post(state, snap, std::slice::from_ref(&p.requestor), &msg, REPLY_CLASS, None, true).await;
}

/// A comment counts when it has three characters or a non-blank one (`ApprovalProcessor.BodyHasComments`).
fn comment_of(raw: &[u8]) -> Option<String> {
    let m = mail_parser::MessageParser::default().parse(raw)?;
    let t: String = m.body_text(0)?.chars().take(10_000).collect();
    let probe: Vec<char> = t.chars().take(3).collect();
    (probe.len() == 3 || probe.iter().any(|c| !c.is_whitespace())).then_some(t)
}

/// `NotificationGenerator.GenerateDecisionNotTakenNotification`: tells a moderator his decision does not apply.
async fn notify_conflict(state: &AppState, snap: &Snapshot, to: &str, raw: &[u8], existing: Option<&Pending>) {
    if to.is_empty() {
        return;
    }
    let subject = mime::header_value(raw, "subject").unwrap_or_default();
    let detail = match existing.and_then(|p| Some((p.decision_maker.clone()?, p.decision_time?, p.status))) {
        Some((maker, t, status)) => {
            let button = if status == Status::Approved { "Approve" } else { "Reject" };
            let when = chrono::DateTime::from_timestamp(t, 0).map(|d| d.format("%m/%d/%Y at %H:%M UTC").to_string()).unwrap_or_default();
            format!("{} has already replied with '{button}' on {when}.", esc(&display_of(snap, &maker).unwrap_or(maker)))
        }
        None => format!("Your decision '{}' wasn't accepted because the request has already been processed.", esc(&subject)),
    };
    let html = html_body("Your decision does not apply.", &[detail], "");
    let arb = arbitration_address(state);
    let msg = build(
        state,
        &Note {
            from: &arb,
            from_name: Some(ARBITRATION_NAME),
            sender: None,
            reply_to: None,
            to: &[to.to_owned()],
            cc: &[],
            subject: &format!("Decision reply that can't be processed:{subject}"),
            message_id: &format!("<{}@{}>", uuid::Uuid::new_v4(), domain(state)),
            in_reply_to: None,
            html: &html,
            attached: None,
        },
    );
    post(state, snap, &[to.to_owned()], &msg, REPLY_CLASS, None, true).await;
}

/// `ApprovalAssistant.HandleEventInternal` for an approved or rejected item.
async fn act(state: &AppState, snap: &Snapshot, mut p: Pending) {
    let Some(raw) = original(state, &p.id) else {
        return;
    };
    let approved = p.status == Status::Approved;
    // SendApprovalRequestUpdate: the other moderators learn the request was decided.
    let maker = p.decision_maker.clone().unwrap_or_default();
    let when = p.decision_time.and_then(|t| chrono::DateTime::from_timestamp(t, 0)).map(|d| d.format("%m/%d/%Y at %H:%M UTC").to_string()).unwrap_or_default();
    let shown = display_of(snap, &maker).unwrap_or_else(|| maker.clone());
    let button = if approved { "Approve" } else { "Reject" };
    let html = html_body("A decision has already been made", &[format!("{} has already replied with '{button}' on {when}.", esc(&shown))], "");
    let arb = arbitration_address(state);
    let recall = build(
        state,
        &Note {
            from: &arb,
            from_name: Some(ARBITRATION_NAME),
            sender: None,
            reply_to: None,
            to: &p.moderators,
            cc: &[],
            subject: &format!("Decision processed: {}", p.subject),
            message_id: &format!("<{}@{}>", uuid::Uuid::new_v4(), domain(state)),
            in_reply_to: Some(&p.request_id),
            html: &html,
            attached: None,
        },
    );
    recall_to_moderators(state, snap, &p, &recall, if approved { 1 } else { 2 }, &shown, p.decision_time.unwrap_or_else(|| chrono::Utc::now().timestamp())).await;
    let original_id = mime::header_value(&raw, "message-id").unwrap_or_default();
    crate::track::moderator_decision(state, approved, &p.log_id, &original_id, &p.requestor, &p.rcpts());
    if approved {
        // ModeratedTransportHandling.ResubmitApprovedMessage: the original goes through the categorizer again, the
        // recipient marked approved (in process: no header can claim it).
        let inb = system_inbound(state, p.rcpts(), true);
        let sender_account = snap.account_for_address(&p.requestor);
        let mut inb = inb;
        inb.forwarding.own = p.own;
        inb.dsn.no_reports = p.no_reports;
        inb.auth_as = sender_account.and_then(|id| snap.account(id)).map(|a| a.address.clone()).or(Some(arbitration_address(state)));
        // A new mail item: its events have their own id (Exchange resubmits the approved message).
        let rcpts: Vec<Rcpt> = p.rcpts().iter().map(|a| Rcpt::new(a)).collect();
        let ids = crate::track::Ids { originating: true, ..crate::track::Ids::next() };
        crate::track::approval_release(state, &ids, &raw, &p.requestor, &maker, &p.log_id, &p.rcpts());
        let resubmit = delivery::deliver(state, &inb, &p.requestor, sender_account, &rcpts, &raw);
        let _ = crate::track::CURRENT.scope(ids, Box::pin(resubmit)).await;
    } else if p.no_reports {
        unreported(state, &p, &raw, "rejected by a moderator");
    } else if p.notify && !p.requestor.is_empty() {
        send_reject_notice(state, snap, &p, &raw).await;
    }
    // The item stays (without its original) until its retention ends: a later vote is told the decision made.
    p.done = true;
    let _ = std::fs::remove_file(dir(state).join(format!("{}.eml", p.id)));
    let _ = save(state, &p, None);
}

/// The recall message (`IPM.Note.Microsoft.Approval.Request.Recall`) to every moderator.
// Delivered to a mailbox, the recall is not stored: the agent runs
// `ApprovalRequestUpdater.TryUpdateExistingApprovalRequest` and answers `ApprovalUpdateSuccess` (lab 2026-12-22: the moderator's Inbox
// has no "Decision processed" item). A moderator that is not a mailbox here gets the message through the transport, where the
// agent of its own server (or its mail client) takes it.
async fn recall_to_moderators(state: &AppState, snap: &Snapshot, p: &Pending, recall: &[u8], decision: i32, maker_display: &str, when: i64) {
    for addr in &p.moderators {
        match snap.account_for_address(addr) {
            Some(id) => {
                update_request(state, snap, id, p, decision, maker_display, when).await;
            }
            None => post(state, snap, std::slice::from_ref(addr), recall, RECALL_CLASS, None, true).await,
        }
    }
}

/// `ApprovalRequestUpdater.FindAndUpdateExistingApprovalRequest` + `VerifyAndUpdateApprovalRequest` in one moderator mailbox:
/// the request (found by its Message-ID) gets `ApprovalDecision`, `ApprovalDecisionMaker`, `ApprovalDecisionTime` (an expiry
/// stamps `ExpiryTime` instead: a decision below 1), is saved and then moved to Deleted Items; the item keeps its content
/// under a new id, so the old id is gone. `true` when a request was updated.
async fn update_request(state: &AppState, _snap: &Snapshot, account: i64, p: &Pending, decision: i32, maker_display: &str, when: i64) -> bool {
    use ex_rules::props::{PropValue, Style};
    use ex_rules::wire::Writer;
    // `FormatApprovalRequestMessageId(local, i, domain)` for i in 0..25: exmail writes only index 0 (the request's Message-ID).
    let Ok(found) = state.store.items_by_message_id(account, &p.request_id).await else { return false };
    let arb = arbitration_address(state);
    let mut request = None;
    for item in found {
        if item.item_class != REQUEST_CLASS {
            continue;
        }
        // `Participant.HasSameEmail(updateMessage.Sender, approvalRequest.Sender)`.
        let Ok(raw) = state.store.item_content(&item).await else { continue };
        if !mime::header_value(&raw, "sender").is_some_and(|v| mime::addresses_in(&v).iter().any(|a| a.eq_ignore_ascii_case(&arb))) {
            continue;
        }
        request = Some(item);
        break;
    }
    let Some(request) = request else { return false };
    let Ok(deleted) = state.store.folder_by_role(account, FolderRole::DeletedItems).await else { return false };
    let Ok(copy) = state.store.copy_item(account, request.id, deleted.id).await else { return false };
    let blob = |tag: u32, val: PropValue| {
        let mut w = Writer::new();
        val.write(&mut w, Style::Nspi);
        PropBlob { tag, value: w.into_vec() }
    };
    let filetime = (when.max(0) as u64) * 10_000_000 + 116_444_736_000_000_000;
    let mut overlay_set = Vec::new();
    if decision < 1 {
        // PidTagExpiryTime.
        overlay_set.push(blob(0x0015_0040, PropValue::SysTime(filetime)));
    } else {
        let guid = uuid::Uuid::from_u128(0x41F2_8F13_83F4_4114_A584_EEDB_5A6B_0BFF);
        let keys = ["ApprovalDecision", "ApprovalDecisionMaker", "ApprovalDecisionTime"].map(|n| ex_store::NamedPropKey::Name { guid, name: n.to_owned() });
        match state.store.named_property_ids(account, &keys, true).await {
            Ok(ids) if ids.len() == 3 && ids.iter().all(Option::is_some) => {
                let id = |i: usize| u32::from(ids[i].unwrap_or_default()) << 16;
                overlay_set.push(blob(id(0) | 0x0003, PropValue::I32(decision)));
                overlay_set.push(blob(id(1) | 0x001F, PropValue::Unicode(maker_display.to_owned())));
                overlay_set.push(blob(id(2) | 0x0040, PropValue::SysTime(filetime)));
            }
            _ => tracing::warn!("allocating the approval decision properties failed"),
        }
    }
    let up = MessageUpdate { overlay_set, ..Default::default() };
    if let Err(e) = state.store.update_message(account, copy.id, up).await {
        tracing::warn!(error = %e, "stamping the decision on an approval request failed");
    }
    let _ = state.store.purge_item(account, request.id).await;
    true
}

/// The decision an approval request carries (`ApprovalDecision`, `ApprovalDecisionMaker`, `ApprovalDecisionTime`), as
/// `ApprovalRequestDataType` reads it. `None` when the request was never updated.
pub struct Decision {
    pub decision: i32,
    pub maker: Option<String>,
    /// Unix seconds.
    pub time: Option<i64>,
}

pub async fn item_decision(state: &AppState, account: i64, item: i64) -> Option<Decision> {
    use ex_rules::props::PropValue;
    let guid = uuid::Uuid::from_u128(0x41F2_8F13_83F4_4114_A584_EEDB_5A6B_0BFF);
    let keys = ["ApprovalDecision", "ApprovalDecisionMaker", "ApprovalDecisionTime"].map(|n| ex_store::NamedPropKey::Name { guid, name: n.to_owned() });
    let ids = state.store.named_property_ids(account, &keys, false).await.ok()?;
    let id = |i: usize| ids.get(i).copied().flatten().map(|v| u32::from(v) << 16);
    let PropValue::I32(decision) = overlay_value(state, account, item, id(0)?, 0x0003).await? else { return None };
    let maker = match overlay_value(state, account, item, id(1)?, 0x001F).await {
        Some(PropValue::Unicode(s)) => Some(s),
        _ => None,
    };
    let time = match overlay_value(state, account, item, id(2)?, 0x0040).await {
        Some(PropValue::SysTime(t)) => Some((t.saturating_sub(116_444_736_000_000_000) / 10_000_000) as i64),
        _ => None,
    };
    Some(Decision { decision, maker, time })
}

/// `ModeratedDLApplication.SendRejectNotification`.
async fn send_reject_notice(state: &AppState, snap: &Snapshot, p: &Pending, _raw: &[u8]) {
    let has_comments = p.comments.as_deref().is_some_and(|c| !c.trim().is_empty());
    let mut details = vec![esc(&recipient_string(&shown(snap, p))), format!("Subject: {}", esc(&p.subject))];
    if has_comments && let Some(c) = &p.comments {
        details.push(esc(c).replace('\n', "<br>\r\n"));
    }
    let html = html_body(
        "Your message was rejected by a moderator for these recipients.",
        &details[..2],
        if has_comments { "Moderator comments:" } else { "" },
    );
    let html = if has_comments { format!("{html}{}", details[2]) } else { html };
    let arb = arbitration_address(state);
    let msg = build(
        state,
        &Note {
            from: &arb,
            from_name: Some(ARBITRATION_NAME),
            sender: None,
            reply_to: None,
            to: std::slice::from_ref(&p.requestor),
            cc: &[],
            subject: &format!("Rejected: {}", p.subject),
            message_id: &format!("<{}@{}>", uuid::Uuid::new_v4(), domain(state)),
            in_reply_to: None,
            html: &html,
            attached: None,
        },
    );
    post(state, snap, std::slice::from_ref(&p.requestor), &msg, REJECT_CLASS, None, true).await;
}

/// `ApprovalAssistant` expiry (`ModeratedDLApplication.OnExpire`): the requests older than their retention end;
/// the sender (when notifications are on) and the moderators are told.
pub async fn expire_due(state: &AppState, now: i64) {
    let due: Vec<Pending> = load_all(state).into_iter().filter(|p| p.expires <= now).collect();
    if due.is_empty() {
        return;
    }
    let snap = match crate::route::directory(state).snapshot().await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(error = %e, "moderation expiry: directory unreadable");
            return;
        }
    };
    let arb = arbitration_address(state);
    for p in due {
        if p.status == Status::Unhandled {
            let names = shown(&snap, &p);
            let recipient = recipient_string(&names);
            if p.no_reports {
                unreported(state, &p, &original(state, &p.id).unwrap_or_default(), "expired without a decision of a moderator");
            } else if p.notify && !p.requestor.is_empty() {
                let html = html_body(
                    "Your message has expired without any moderator decision for the following recipients.",
                    &[esc(&recipient), format!("Subject: {}", esc(&p.subject))],
                    "",
                );
                let msg = build(state, &Note { from: &arb, from_name: Some(ARBITRATION_NAME), sender: None, reply_to: None, to: std::slice::from_ref(&p.requestor), cc: &[], subject: &format!("Expired: {}", p.subject), message_id: &format!("<{}@{}>", uuid::Uuid::new_v4(), domain(state)), in_reply_to: None, html: &html, attached: None });
                post(state, &snap, std::slice::from_ref(&p.requestor), &msg, REPLY_CLASS, None, true).await;
            }
            let sender_name = display_of(&snap, &p.requestor).unwrap_or_else(|| p.requestor.clone());
            let html = html_body(
                "The message has been returned to the sender because no decision was made.",
                &[
                    "<br>".into(),
                    esc(&format!("{sender_name} requested your approval of the attached message for delivery to the following recipient. Because no moderation decision was made within {EXPIRY_DAYS} days, the message has been returned to the sender.")),
                    "<br>".into(),
                    esc(&recipient),
                ],
                "",
            );
            let msg = build(state, &Note { from: &arb, from_name: Some(ARBITRATION_NAME), sender: None, reply_to: None, to: &p.moderators, cc: &[], subject: &format!("Expired: {}", p.subject), message_id: &format!("<{}@{}>", uuid::Uuid::new_v4(), domain(state)), in_reply_to: Some(&p.request_id), html: &html, attached: None });
            recall_to_moderators(state, &snap, &p, &msg, 0, "", now).await;
        }
        remove(state, &p.id);
    }
}

/// The slow loop that stands for the retention move of the approval items (ELC): once a minute.
pub async fn run_expiry(state: AppState) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        expire_due(&state, chrono::Utc::now().timestamp()).await;
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Votes sent by EWS, OWA (service.svc) and other clients that write the reply as a store item.

/// The voting options of a `PidLidVerbStream`: the display names of the user options (`PropertyCopyLike.VotingButton`).
/// Bounded and total: a stream that does not parse has no options.
pub fn verb_options(stream: &[u8]) -> Vec<String> {
    verb_option_data(stream).into_iter().map(|(n, _)| n).collect()
}

/// [`verb_options`] with each option's `SendPrompt` (None 0, Send 1, VotingOption 2).
pub fn verb_option_data(stream: &[u8]) -> Vec<(String, i32)> {
    struct Cur<'a>(&'a [u8]);
    impl Cur<'_> {
        fn take(&mut self, n: usize) -> Option<&[u8]> {
            let (a, b) = self.0.split_at_checked(n)?;
            self.0 = b;
            Some(a)
        }
        fn i32(&mut self) -> Option<i32> {
            self.take(4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        }
        fn u16(&mut self) -> Option<u16> {
            self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
        }
        /// A string: one length byte, or 0xFF and a 16 bit length; `wide` counts UTF-16 units.
        fn string(&mut self, wide: bool) -> Option<String> {
            let first = *self.take(1)?.first()?;
            let n = if first == 255 { usize::from(self.u16()?) } else { usize::from(first) };
            if wide {
                let bytes = self.take(n.checked_mul(2)?)?;
                let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                Some(String::from_utf16_lossy(&units))
            } else {
                self.take(n).map(|b| String::from_utf8_lossy(b).into_owned())
            }
        }
    }
    let parse = || -> Option<Vec<(String, i32)>> {
        let mut c = Cur(stream);
        c.u16()?;
        let count = usize::try_from(c.i32()?).ok().filter(|n| *n <= 64)?;
        let mut options = Vec::new();
        for _ in 0..count {
            let copy_like = c.i32()?;
            let name = c.string(false)?;
            for _ in 0..3 {
                c.string(false)?; // class, form, prefix
            }
            c.i32()?; // reply style
            c.string(false)?; // template
            c.take(8)?; // use prefix, enabled
            let send_prompt = c.i32()?;
            c.take(12)?; // show verb, verb id, position
            options.push((copy_like, name, send_prompt));
        }
        // The tail: the display name and the prefix of every option again, in UTF-16 (absent in a version 102 stream).
        let mut wide = Vec::new();
        if c.u16().is_some() {
            for _ in 0..count {
                match (c.string(true), c.string(true)) {
                    (Some(n), Some(_)) => wide.push(n),
                    _ => break,
                }
            }
        }
        Some(options.into_iter().enumerate().filter(|(_, (k, _, _))| *k == 4).map(|(i, (_, n, p))| (wide.get(i).cloned().unwrap_or(n), p)).collect())
    };
    parse().unwrap_or_default()
}

/// The value of an overlay property of the mailbox's id for a named property.
async fn overlay_value(state: &AppState, account: i64, item: i64, tag: u32, ptype: u16) -> Option<ex_rules::props::PropValue> {
    use ex_rules::props::{PropTag, PropValue, Style};
    let overlay = state.store.item_overlay(account, item).await.ok()?;
    let b = overlay.iter().find(|b| PropTag(b.tag).id() == PropTag(tag).id() && PropTag(b.tag).ptype() == ptype)?;
    PropValue::read(&mut ex_rules::wire::Reader::new(&b.value), ptype, Style::Nspi).ok()
}

async fn named_common(state: &AppState, account: i64, lid: u32) -> Option<u16> {
    let key = ex_store::NamedPropKey::Lid { guid: uuid::Uuid::from_u128(0x0006_2008_0000_0000_c000_0000_0000_0046), lid };
    state.store.named_property_ids(account, &[key], false).await.ok()?.into_iter().next().flatten()
}

/// The voting options of the approval request or voting message `item` (its `PidLidVerbStream`).
pub async fn item_options(state: &AppState, account: i64, item: i64) -> Option<Vec<String>> {
    Some(item_option_data(state, account, item).await?.into_iter().map(|(n, _)| n).collect())
}

/// [`item_options`] with the `SendPrompt` of each.
pub async fn item_option_data(state: &AppState, account: i64, item: i64) -> Option<Vec<(String, i32)>> {
    let id = named_common(state, account, 0x8520).await?;
    match overlay_value(state, account, item, u32::from(id) << 16, 0x0102).await? {
        ex_rules::props::PropValue::Binary(b) => Some(verb_option_data(&b)),
        _ => None,
    }
}

/// The vote a stored message carries: `PidLidVerbResponse` (PSETID_Common 0x8524) and `PidTagReportTag`. `None` when the
/// message has no response text.
// The hop stays in process here (see `delivery::Vote`).
pub async fn item_vote(state: &AppState, account: i64, item: i64) -> Option<Vote> {
    let id = named_common(state, account, 0x8524).await?;
    let ex_rules::props::PropValue::Unicode(response) = overlay_value(state, account, item, u32::from(id) << 16, 0x001F).await? else { return None };
    if response.is_empty() {
        return None;
    }
    let report_tag = match overlay_value(state, account, item, 0x0031_0102, 0x0102).await {
        Some(ex_rules::props::PropValue::Binary(b)) => b,
        _ => Vec::new(),
    };
    Some(Vote { response, report_tag })
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn recipient_strings_follow_the_rule() {
        let l: Vec<String> = (0..5).map(|i| format!("r{i}")).collect();
        assert_eq!(recipient_string(&l), "r0; r1; r2; r3; r4");
        let l: Vec<String> = (0..7).map(|i| format!("r{i}")).collect();
        assert_eq!(recipient_string(&l), "r0; r1; r2; r3; r4; r5; r6");
        let l: Vec<String> = (0..60).map(|i| format!("r{i}")).collect();
        let s = recipient_string(&l);
        assert!(s.ends_with("; 20 more. To see the full list of recipients, open the original message."), "{s}");
    }

    /// Reads the blob back like `VotingInfo.Read`.
    fn read_verbs(b: &[u8]) -> Vec<(String, String, i32, i32)> {
        struct R<'a>(&'a [u8], usize);
        impl R<'_> {
            fn u16(&mut self) -> u16 { let v = u16::from_le_bytes([self.0[self.1], self.0[self.1 + 1]]); self.1 += 2; v }
            fn i32(&mut self) -> i32 { let v = i32::from_le_bytes(self.0[self.1..self.1 + 4].try_into().unwrap()); self.1 += 4; v }
            fn str(&mut self, wide: bool) -> String {
                let mut n = self.0[self.1] as usize;
                self.1 += 1;
                if n == 255 { n = self.u16() as usize; }
                if wide {
                    let u: Vec<u16> = (0..n).map(|_| self.u16()).collect();
                    String::from_utf16(&u).unwrap()
                } else {
                    let v = String::from_utf8(self.0[self.1..self.1 + n].to_vec()).unwrap();
                    self.1 += n;
                    v
                }
            }
        }
        let mut r = R(b, 0);
        assert_eq!(r.u16(), 258);
        let n = r.i32();
        let mut rows = vec![];
        for _ in 0..n {
            r.i32();
            let name = r.str(false);
            r.str(false);
            r.str(false);
            let prefix = r.str(false);
            r.i32();
            r.str(false);
            r.i32();
            r.i32();
            let prompt = r.i32();
            r.i32();
            let id = r.i32();
            r.i32();
            rows.push((name, prefix, prompt, id));
        }
        assert_eq!(r.u16(), 260);
        for row in &rows {
            assert_eq!(r.str(true), row.0);
            assert_eq!(r.str(true), row.1);
        }
        assert_eq!(r.1, b.len(), "nothing left over");
        rows
    }

    #[test]
    fn the_options_are_read_back_from_the_verb_stream() {
        assert_eq!(verb_option_data(&verb_stream(true)), [("Approve".to_owned(), 1), ("Reject".to_owned(), 2)]);
        assert_eq!(verb_option_data(&verb_stream(false)), [("Approve".to_owned(), 1), ("Reject".to_owned(), 1)]);
        let s = verb_stream(true);
        for cut in 0..s.len() {
            let _ = verb_options(&s[..cut]);
        }
        assert!(verb_options(&s[..40]).is_empty());
        assert!(verb_options(&[]).is_empty());
    }

    #[test]
    fn the_verb_stream_is_the_labs_byte_for_byte() {
        // PidLidVerbStream of an approval request the lab Exchange SE delivered (notifications Always), read over EWS.
        let lab = "02010600000000000000055265706c790849504d2e4e6f7465074d6573736167650252450500000000000000000100000000000000020000006600000002000000010000000c5265706c7920746f20416c6c0849504d2e4e6f7465074d65737361676502524505000000000000000001000000000000000200000067000000030000000200000007466f72776172640849504d2e4e6f7465074d6573736167650246570500000000000000000100000000000000020000006800000004000000030000000f5265706c7920746f20466f6c6465720849504d2e506f737404506f7374000500000000000000000100000000000000020000006c000000080000000400000007417070726f76650849504d2e4e6f74650007417070726f766500000000000000000001000000010000000200000001000000ffffffff040000000652656a6563740849504d2e4e6f7465000652656a65637400000000000000000001000000020000000200000002000000ffffffff0401055200650070006c00790002520045000c5200650070006c007900200074006f00200041006c006c0002520045000746006f007200770061007200640002460057000f5200650070006c007900200074006f00200046006f006c00640065007200000741007000700072006f00760065000741007000700072006f007600650006520065006a0065006300740006520065006a00650063007400";
        let hex: String = verb_stream(true).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, lab);
    }

    #[test]
    fn the_verb_stream_has_the_default_verbs_and_the_two_buttons() {
        let rows = read_verbs(&verb_stream(true));
        let names: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(names, ["Reply", "Reply to All", "Forward", "Reply to Folder", "Approve", "Reject"]);
        assert_eq!(rows[4], ("Approve".into(), "Approve".into(), 1, 1));
        assert_eq!(rows[5], ("Reject".into(), "Reject".into(), 2, 2), "Reject asks for comments when notifications are on");
        assert_eq!(read_verbs(&verb_stream(false))[5].2, 1);
    }
}
