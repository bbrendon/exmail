//! The Exchange anti-spam transport agents on the Mailbox server: Connection Filtering, Sender ID, Sender Filter,
//! Recipient Filter and Content Filter, run in the order of the original agents for anonymous mail on port 25.
//! Authenticated submissions and everything else bypass them (the agents' `ExternalMailEnabled` /
//! `InternalMailEnabled` policy: external, anonymous mail is what they filter).
//!
//! See `docs/antispam.md`.
//!
//! On a Mailbox server the agents see the message after the Frontend Transport service proxied it, so every
//! decision is taken once the headers have arrived (Connection Filtering uses the client address, as its
//! `OnEndOfHeaders` handler does there) and is answered after DATA; only the Recipient Filter acts on `RCPT TO`.

pub mod content;
pub mod ip;
pub mod junk;
pub mod spf;

use crate::{delivery, dns::Lookups, mime};
use ex_core::config::{BlockedSenderAction, RecipientBlockedSenderAction, SenderIdAction};
use ex_http::AppState;
use spf::Status;
use std::net::IpAddr;

/// An SMTP answer: the code and `"<enhanced status> <text>"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub code: u16,
    pub text: String,
}

impl Reply {
    fn new(code: u16, enhanced: &str, text: impl AsRef<str>) -> Self {
        Self { code, text: format!("{enhanced} {}", text.as_ref()) }
    }
}

/// How the transaction ends for the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Deliver to `Outcome::deliver` and answer as usual.
    Accept,
    /// Refuse the message.
    Reject(Reply),
    /// Answer "queued" but deliver nothing (`RejectMessage` with a 250 response: the agents' delete action).
    Delete(Reply),
}

/// What the agents decided about one message.
#[derive(Debug)]
pub struct Outcome {
    pub verdict: Verdict,
    /// Headers for the delivered copy (SenderId, SCL, PCL, Antispam-Report ...), in order.
    pub stamps: String,
    pub scl: Option<i32>,
    /// Recipients that stay in the transaction.
    pub deliver: Vec<String>,
    /// Recipients refused individually: address and `"<code> <text>"`, reported to the sender.
    pub rejected: Vec<(String, String)>,
    /// Recipients whose copy goes to the quarantine mailbox.
    pub quarantined: Vec<String>,
}

/// The facts about the message the agents work on. `raw` has been through the header firewall.
pub struct Message<'a> {
    pub peer: IpAddr,
    pub helo: &'a str,
    pub mail_from: &'a str,
    pub rcpts: &'a [String],
    pub raw: &'a [u8],
}

/// Whether the agents look at this session at all: installed (`enabled`), port 25, not authenticated.
pub fn applies(state: &AppState, mode: crate::Mode, authenticated: bool) -> bool {
    state.config.antispam.enabled && mode == crate::Mode::Relay && !authenticated
}

/// Whether the agents are installed and the client address is on the IP Allow List.
pub fn on_ip_allow_list(state: &AppState, ip: IpAddr) -> bool {
    let allow = &state.config.antispam.ip_allow_list;
    state.config.antispam.enabled && on(allow.enabled, allow.external_mail_enabled) && ip::listed(&allow.entries, ip, now())
}

/// `CommonUtils.IsEnabled` for an anonymous (external) session.
fn on(enabled: bool, external: bool) -> bool {
    enabled && external
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn eq(list: &[String], addr: &str) -> bool {
    list.iter().any(|a| a.eq_ignore_ascii_case(addr))
}

// ---------------------------------------------------------------------------------------------------- RCPT TO

/// The Recipient Filter's answer to `RCPT TO` (`RecipientFilterAgent.RcptToHandler`): `None` accepts. `known` is
/// whether the address resolves to a recipient, `accepted_domain` whether it is in one of our domains.
pub fn recipient_filter(state: &AppState, addr: &str, known: bool, looked_up: bool) -> Option<Reply> {
    // `looked_up`: the recipient's accepted domain has `AddressBookEnabled` (RecipientFilterAgent: `UseAddressBook`).
    let c = &state.config.antispam;
    let f = &c.recipient_filter;
    if !c.enabled || !on(f.enabled, f.external_mail_enabled) {
        return None;
    }
    let not_found = || Reply::new(550, "5.1.10", format!("RESOLVER.ADR.RecipientNotFound; Recipient {addr} not found by SMTP address lookup"));
    if f.recipient_validation_enabled && looked_up && !known {
        return Some(not_found());
    }
    if f.block_list_enabled && eq(&f.blocked_recipients, addr) {
        return Some(not_found());
    }
    None
}

/// Whether unknown recipients of accepted domains are accepted at `RCPT TO` and bounced after DATA instead
/// (the Recipient Filter is installed but `RecipientValidationEnabled` is off).
pub fn accepts_unknown_recipients(state: &AppState) -> bool {
    let c = &state.config.antispam;
    c.enabled && on(c.recipient_filter.enabled, c.recipient_filter.external_mail_enabled) && !c.recipient_filter.recipient_validation_enabled
}

// ---------------------------------------------------------------------------------------------------- the pipeline

struct Ctx<'a> {
    state: &'a AppState,
    m: &'a Message<'a>,
    out: Outcome,
    stamps: Vec<String>,
    on_allow_list: bool,
    sender_id: Option<Status>,
}

impl Ctx<'_> {
    fn stamp(&mut self, name: &str, value: &str) {
        self.stamps.push(format!("{name}: {value}"));
    }

    fn reject_all(&mut self, r: Reply) {
        self.out.verdict = Verdict::Reject(r);
        self.out.deliver.clear();
    }

    /// Removes `gone` from the recipients; with `reply` they are reported to the sender as refused.
    fn remove(&mut self, gone: &[String], reply: Option<&Reply>) {
        self.out.deliver.retain(|r| !gone.iter().any(|g| g.eq_ignore_ascii_case(r)));
        if let Some(r) = reply {
            for g in gone {
                self.out.rejected.push((g.clone(), format!("{} {}", r.code, r.text)));
            }
        }
    }

    fn done(&self) -> bool {
        self.out.verdict != Verdict::Accept
    }
}

/// Runs the agents over a message, in the order Exchange gives them: Connection Filtering, Sender ID, Sender
/// Filter (all at end of headers), then the Content Filter (end of data).
pub async fn scan(state: &AppState, m: &Message<'_>) -> Outcome {
    let mut c = Ctx {
        state,
        m,
        out: Outcome { verdict: Verdict::Accept, stamps: String::new(), scl: None, deliver: m.rcpts.to_vec(), rejected: vec![], quarantined: vec![] },
        stamps: vec![],
        on_allow_list: false,
        sender_id: None,
    };
    connection_filtering(&mut c).await;
    if !c.done() {
        sender_id(&mut c).await;
    }
    if !c.done() {
        sender_filter(&mut c).await;
    }
    if !c.done() {
        content_filter(&mut c).await;
    }
    let mut out = c.out;
    out.stamps = c.stamps.iter().map(|s| format!("{s}\r\n")).collect();
    out
}

// ------------------------------------------------------------------------------------- Connection Filtering

async fn connection_filtering(c: &mut Ctx<'_>) {
    let cfg = &c.state.config.antispam;
    let ip = c.m.peer;
    let (allow, block, prov) = (&cfg.ip_allow_list, &cfg.ip_block_list, &cfg.ip_block_list_providers);
    let (allow_on, block_on) = (on(allow.enabled, allow.external_mail_enabled), on(block.enabled, block.external_mail_enabled));
    // OnEndOfHeadersIPFilterHandler
    if allow_on && ip::listed(&allow.entries, ip, now()) {
        c.on_allow_list = true;
        return;
    }
    if block_on && ip::listed(&block.entries, ip, now()) {
        let template = &block.static_entry_rejection_response;
        let text = ip::format_template(template, &[&ip.to_string()]).unwrap_or_else(|| template.clone());
        c.reject_all(Reply::new(550, "5.7.107", text));
        return;
    }
    // OnEndOfHeadersRBLFilterHandler
    if !on(prov.enabled, prov.external_mail_enabled) || cfg.block_list_providers.is_empty() {
        return;
    }
    let bypassed: Vec<String> = c.out.deliver.iter().filter(|r| eq(&prov.bypassed_recipients, r)).cloned().collect();
    if bypassed.len() == c.out.deliver.len() {
        return;
    }
    let Ok(dns) = Lookups::for_config(&c.state.config.dns) else { return };
    if let Some((p, text)) = ip::query_providers(&dns, &cfg.block_list_providers, ip).await {
        tracing::info!(peer = %ip, provider = %p.name, "connection filtering: client address is on a block list");
        let reply = Reply::new(550, "5.7.107", text);
        if bypassed.is_empty() {
            c.reject_all(reply);
        } else {
            let gone: Vec<String> = c.out.deliver.iter().filter(|r| !bypassed.contains(r)).cloned().collect();
            c.remove(&gone, Some(&reply));
        }
    }
}

// ------------------------------------------------------------------------------------------- Sender ID

/// `PartnerUtils.GetPurportedResponsibleAddress` (RFC 4407): Resent-Sender, else the top Resent-From block, else
/// Sender, else From; a header with more than one address, or a second Sender / From, yields no PRA.
pub fn purported_responsible_address(raw: &[u8]) -> Option<String> {
    let (mut resent_sender, mut resent_from, mut sender, mut from) = (None::<String>, None::<String>, None::<String>, None::<String>);
    let (mut dup_sender, mut dup_from) = (false, false);
    for (name, value) in mime::headers(raw) {
        if value.trim().is_empty() {
            continue;
        }
        match name.to_ascii_lowercase().as_str() {
            "resent-sender" => {
                resent_sender = Some(value);
                break;
            }
            "resent-from" => resent_from = Some(value),
            "received" | "return-path" if resent_from.is_some() => break,
            "sender" if sender.is_none() => sender = Some(value),
            "sender" => dup_sender = true,
            "from" if from.is_none() => from = Some(value),
            "from" => dup_from = true,
            _ => {}
        }
    }
    let header = if resent_sender.is_some() {
        resent_sender
    } else if resent_from.is_some() {
        resent_from
    } else if sender.is_some() {
        if dup_sender { None } else { sender }
    } else if dup_from {
        None
    } else {
        from
    }?;
    let addrs = mime::addresses_in(&header);
    match addrs.as_slice() {
        [one] => Some(one.clone()),
        _ => None,
    }
}

/// The `Received-SPF` text of the original for a result.
fn received_spf(status: Status, receiver: &str, pra: &str, ip: IpAddr, helo: &str) -> String {
    match status {
        Status::Pass => format!("Pass ({receiver}: domain of {pra} designates {ip} as permitted sender) receiver={receiver}; client-ip={ip}; helo={helo};"),
        Status::Fail => format!("Fail ({receiver}: domain of {pra} does not designate {ip} as permitted sender) receiver={receiver}; client-ip={ip}; helo={helo};"),
        Status::Neutral => format!("Neutral ({receiver}: {ip} is neither permitted nor denied by domain of {pra})"),
        Status::None => format!("None ({receiver}: {pra} does not designate permitted sender hosts)"),
        Status::PermError => format!("PermError ({receiver}: domain of {pra} used an invalid SPF mechanism)"),
        Status::SoftFail => format!("SoftFail ({receiver}: domain of transitioning {pra} discourages use of {ip} as permitted sender)"),
        Status::TempError => format!("TempError ({receiver}: error in processing during lookup of {pra}: DNS timeout)"),
    }
}

async fn sender_id(c: &mut Ctx<'_>) {
    let cfg = &c.state.config.antispam;
    let s = &cfg.sender_id;
    if !on(s.enabled, s.external_mail_enabled) || c.on_allow_list {
        return;
    }
    let bypassed: Vec<String> = c.out.deliver.iter().filter(|r| eq(&s.bypassed_recipients, r)).cloned().collect();
    if bypassed.len() == c.out.deliver.len() {
        return;
    }
    let receiver = c.state.config.hostname.clone();
    let (ip, helo) = (c.m.peer, c.m.helo.to_owned());
    let pra = purported_responsible_address(c.m.raw).filter(|p| p.rsplit_once('@').is_some_and(|(l, d)| !l.is_empty() && !d.is_empty()));
    let Some(pra) = pra else {
        // ActOnNoPRA
        match s.spoofed_domain_action {
            SenderIdAction::StampStatus => c.sender_id = Some(Status::None),
            SenderIdAction::Delete => return sender_id_delete(c, &bypassed),
            SenderIdAction::Reject => return sender_id_reject(c, Reply::new(550, "5.7.108", "SenderIdAgent; Missing purported responsible address"), &bypassed),
        }
        c.stamp("Received-SPF", &received_spf(Status::None, &receiver, "invalid address", ip, &helo));
        return;
    };
    let domain = pra.rsplit_once('@').map_or("", |(_, d)| d).to_owned();
    c.stamp("X-MS-Exchange-Organization-PRD", &domain);
    if s.bypassed_sender_domains.iter().any(|d| d.eq_ignore_ascii_case(&domain)) {
        return;
    }
    let result = match Lookups::for_config(&c.state.config.dns) {
        Ok(dns) => {
            spf::check_host(&spf::Request { dns: &dns, ip, pra: &pra, helo: &helo, receiver: &receiver, explain: s.spoofed_domain_action == SenderIdAction::Reject, now: now() }).await
        }
        // No DNS server to ask: the original answers TempError.
        Err(_) => spf::SenderIdResult { status: Status::TempError, fail_reason: None, explanation: None },
    };
    c.sender_id = Some(result.status);
    c.stamp("X-MS-Exchange-Organization-SenderIdResult", result.status.name());
    match result.status {
        Status::Fail => match s.spoofed_domain_action {
            SenderIdAction::Reject => {
                let why = result.fail_reason.map_or("Not Permitted", spf::FailReason::text);
                let text = match &result.explanation {
                    Some(e) => format!("Sender ID (PRA) {why} - {e}"),
                    None => format!("Sender ID (PRA) {why}"),
                };
                c.stamp("Received-SPF", &received_spf(result.status, &receiver, &pra, ip, &helo));
                return sender_id_reject(c, Reply::new(550, "5.7.1", text), &bypassed);
            }
            SenderIdAction::Delete => {
                c.stamp("Received-SPF", &received_spf(result.status, &receiver, &pra, ip, &helo));
                return sender_id_delete(c, &bypassed);
            }
            SenderIdAction::StampStatus => {}
        },
        Status::TempError => match s.temp_error_action {
            SenderIdAction::Reject => return sender_id_reject(c, Reply::new(450, "4.4.3", "Sender ID check is temporarily unavailable"), &bypassed),
            SenderIdAction::Delete => return sender_id_delete(c, &bypassed),
            SenderIdAction::StampStatus => {}
        },
        _ => {}
    }
    c.stamp("Received-SPF", &received_spf(result.status, &receiver, &pra, ip, &helo));
}

fn sender_id_reject(c: &mut Ctx<'_>, reply: Reply, bypassed: &[String]) {
    if bypassed.is_empty() {
        c.reject_all(reply);
    } else {
        let gone: Vec<String> = c.out.deliver.iter().filter(|r| !bypassed.contains(r)).cloned().collect();
        c.remove(&gone, Some(&reply));
    }
}

fn sender_id_delete(c: &mut Ctx<'_>, bypassed: &[String]) {
    if bypassed.is_empty() {
        let r = queued(c.m.raw);
        c.out.verdict = Verdict::Delete(r);
        c.out.deliver.clear();
    } else {
        let gone: Vec<String> = c.out.deliver.iter().filter(|r| !bypassed.contains(r)).cloned().collect();
        c.remove(&gone, None);
    }
}

/// `SmtpResponse.QueuedMailForDelivery(messageId)`.
fn queued(raw: &[u8]) -> Reply {
    Reply { code: 250, text: format!("2.6.0 {} Queued mail for delivery", mime::header_value(raw, "message-id").unwrap_or_else(|| "<unknown>".into())) }
}

// ------------------------------------------------------------------------------------------ Sender Filter

/// `BlockedSenders.IsBlocked`: the exact address, the exact domain of `blocked_domains`, or the domain or a subdomain
/// of `blocked_domain_and_subdomains`.
pub fn sender_is_blocked(f: &ex_core::config::SenderFilter, addr: &str) -> bool {
    if eq(&f.blocked_senders, addr) {
        return true;
    }
    let domain = addr.rsplit_once('@').map_or("", |(_, d)| d).to_ascii_lowercase();
    if domain.is_empty() {
        return false;
    }
    f.blocked_domains.iter().any(|d| d.eq_ignore_ascii_case(&domain))
        || f.blocked_domain_and_subdomains.iter().any(|d| {
            let d = d.to_ascii_lowercase();
            domain == d || domain.ends_with(&format!(".{d}"))
        })
}

const SENDER_FILTER_REJECT: (&str, &str) = ("5.7.105", "SenderFilterAgent; Sender denied as sender's email address is on SenderFilterConfig list");

async fn sender_filter(c: &mut Ctx<'_>) {
    let f = &c.state.config.antispam.sender_filter;
    if !on(f.enabled, f.external_mail_enabled) {
        return;
    }
    let reject = Reply::new(554, SENDER_FILTER_REJECT.0, SENDER_FILTER_REJECT.1);
    // MailFromHandler and EndOfHeadersHandler: the envelope sender, then the Sender / From headers; with no
    // header sender at all, a blank envelope sender may be refused.
    let mail_from = c.m.mail_from;
    let mut header_senders: Vec<String> = vec![];
    for h in ["sender", "from"] {
        for v in mime::header_values(c.m.raw, h) {
            header_senders.extend(mime::addresses_in(&v));
        }
    }
    let blocked = (!mail_from.is_empty() && sender_is_blocked(f, mail_from))
        || if header_senders.is_empty() {
            f.blank_sender_blocking_enabled && mail_from.is_empty()
        } else {
            header_senders.iter().any(|s| !s.eq_ignore_ascii_case(mail_from) && sender_is_blocked(f, s))
        };
    if blocked && f.action == BlockedSenderAction::Reject {
        return c.reject_all(reject);
    }
    // EnforcePerRecipientBlockedSenders: each recipient's own blocked senders list.
    let Some(sender) = header_senders.first().cloned() else { return };
    let p2 = junk::p2_recipients(c.m.raw);
    let mut blocked_rcpts = vec![];
    for r in c.out.deliver.clone() {
        let Ok(Some(acct)) = delivery::lookup_account(c.state, &r).await else { continue };
        let lists = junk::load(c.state, acct.id).await;
        if lists.is_blocked_sender(&sender) && !lists.is_safe_sender(&sender) && !lists.is_safe_recipient(&p2) {
            blocked_rcpts.push(r);
        }
    }
    if blocked_rcpts.is_empty() {
        return;
    }
    let all = blocked_rcpts.len() == c.out.deliver.len();
    match (f.recipient_blocked_sender_action, all) {
        (RecipientBlockedSenderAction::Reject, true) => c.reject_all(reject),
        (RecipientBlockedSenderAction::Reject, false) => c.remove(&blocked_rcpts, Some(&reject)),
        (RecipientBlockedSenderAction::Delete, true) => {
            c.out.verdict = Verdict::Delete(queued(c.m.raw));
            c.out.deliver.clear();
        }
        (RecipientBlockedSenderAction::Delete, false) => c.remove(&blocked_rcpts, None),
    }
}

// ----------------------------------------------------------------------------------------- Content Filter

#[derive(Clone, Copy, PartialEq, Eq)]
enum Bypass {
    SafeSender,
    SafeRecipient,
    Configured,
}

async fn content_filter(c: &mut Ctx<'_>) {
    let cfg = &c.state.config.antispam;
    let f = &cfg.content_filter;
    if !on(f.enabled, f.external_mail_enabled) {
        return; // "SCL not available: policy is disabled."
    }
    let raw = c.m.raw;
    let sender = junk::sender_of(raw, "");
    // A failed Sender ID check voids the per-recipient safe lists: they would be spoofable.
    let hard_fail = c.sender_id == Some(Status::Fail);
    let p2 = junk::p2_recipients(raw);
    // IsScanNeeded: IP allow list, bypassed sender, all recipients bypassed.
    let mut why: Option<&str> = None;
    if c.on_allow_list {
        why = Some("IPOnAllowList");
    } else if content::sender_bypassed(f, &sender) {
        why = Some("ContentFilterConfigBypassedSender");
    }
    let mut bypass: Vec<Option<Bypass>> = vec![];
    let mut quarantine_ok = false;
    if let Some(q) = &f.quarantine_mailbox {
        quarantine_ok = delivery::lookup_account(c.state, q).await.ok().flatten().is_some();
    }
    for r in &c.out.deliver {
        let mut b = None;
        if let Ok(Some(acct)) = delivery::lookup_account(c.state, r).await {
            let lists = junk::load(c.state, acct.id).await;
            if !hard_fail && !sender.is_empty() && lists.is_safe_sender(&sender) {
                b = Some(Bypass::SafeSender);
            } else if !hard_fail && lists.is_safe_recipient(&p2) {
                b = Some(Bypass::SafeRecipient);
            }
        }
        if b.is_none() && eq(&f.bypassed_recipients, r) {
            b = Some(Bypass::Configured);
        }
        bypass.push(b);
    }
    let n = bypass.len();
    if why.is_none() && n > 0 && bypass.iter().all(Option::is_some) {
        let count = |k: Bypass| bypass.iter().filter(|b| **b == Some(k)).count();
        why = Some(if count(Bypass::SafeSender) == n {
            "SenderOnRecipientSafeSendersList"
        } else if count(Bypass::SafeRecipient) == n {
            "P2RecipientOnSafeRecipientsList"
        } else if count(Bypass::Configured) == n {
            "ContentFilterConfigBypassedRecipient"
        } else {
            "SenderOnRecipientSafeSendersList Or P2RecipientOnSafeRecipientsList Or ContentFilterConfigBypassedRecipient"
        });
    }
    if let Some(w) = why {
        c.stamp("X-MS-Exchange-Organization-Antispam-Report", w);
        c.stamp("X-MS-Exchange-Organization-SCL", "-1");
        c.out.scl = Some(-1);
        return;
    }
    // ScanMessage: SmartScreen is not available; the custom word list is the content signal.
    let mut report = vec![format!("SID:SenderIDStatus {}", c.sender_id.unwrap_or(Status::None).name())];
    let scl = match content::custom_words(&f.phrases, &content::text_of(raw)) {
        content::WordVerdict::Good => 0,
        content::WordVerdict::Bad => {
            report.push("CW:CustomList".into());
            9
        }
        content::WordVerdict::None => 0,
    };
    report.push(format!("OrigIP:{}", c.m.peer));
    c.stamp("X-MS-Exchange-Organization-SCL", &scl.to_string());
    // No phishing evidence is available either; the original stamps 2 in that case on the lab server.
    c.stamp("X-MS-Exchange-Organization-PCL", "2");
    c.stamp("X-MS-Exchange-Organization-Antispam-Report", &report.join(";"));
    c.out.scl = Some(scl);
    act_on_message(c, scl, &bypass, quarantine_ok);
}

/// `ActOnMessage`: per recipient bypass, delete, reject or quarantine.
fn act_on_message(c: &mut Ctx<'_>, scl: i32, bypass: &[Option<Bypass>], quarantine_ok: bool) {
    let f = &c.state.config.antispam.content_filter;
    let rcpts = c.out.deliver.clone();
    let (mut keep, mut delete, mut reject, mut quarantine) = (vec![], vec![], vec![], vec![]);
    for (r, b) in rcpts.iter().zip(bypass) {
        let a = if b.is_some() { content::Action::Bypass } else { content::action(f, scl, quarantine_ok) };
        match a {
            content::Action::Bypass => keep.push(r.clone()),
            content::Action::Delete => delete.push(r.clone()),
            content::Action::Reject => reject.push(r.clone()),
            content::Action::Quarantine => quarantine.push(r.clone()),
        }
    }
    if keep.len() == rcpts.len() {
        return;
    }
    let total = rcpts.len();
    let mut kept = rcpts.clone();
    if !delete.is_empty() {
        if delete.len() == total {
            c.out.verdict = Verdict::Delete(queued(c.m.raw));
            c.out.deliver.clear();
            return;
        }
        kept.retain(|r| !delete.contains(r));
    }
    if !reject.is_empty() {
        let reply = Reply::new(550, "5.7.1", &f.rejection_response);
        if reject.len() == total {
            return c.reject_all(reply);
        }
        kept.retain(|r| !reject.contains(r));
        for r in &reject {
            c.out.rejected.push((r.clone(), format!("{} {}", reply.code, reply.text)));
        }
    }
    if !quarantine.is_empty() {
        kept.retain(|r| !quarantine.contains(r));
        c.out.quarantined = quarantine;
    }
    c.out.deliver = kept;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ex_core::config::SenderFilter;

    fn pra(headers: &str) -> Option<String> {
        purported_responsible_address(format!("{headers}\r\nSubject: x\r\n\r\nbody").as_bytes())
    }

    #[test]
    fn purported_responsible_address_follows_rfc_4407() {
        assert_eq!(pra("From: a@x.test").as_deref(), Some("a@x.test"));
        assert_eq!(pra("From: A <a@x.test>\r\nSender: s@y.test").as_deref(), Some("s@y.test"), "Sender beats From");
        assert_eq!(pra("Resent-From: r@z.test\r\nSender: s@y.test\r\nFrom: a@x.test").as_deref(), Some("r@z.test"), "a Resent block beats Sender");
        assert_eq!(pra("Resent-Sender: rs@z.test\r\nResent-From: r@z.test\r\nFrom: a@x.test").as_deref(), Some("rs@z.test"));
        assert_eq!(pra("From: a@x.test, b@x.test"), None, "two authors, no PRA");
        assert_eq!(pra("From: a@x.test\r\nFrom: b@x.test"), None, "two From headers");
        assert_eq!(pra("Sender: s@y.test\r\nSender: t@y.test\r\nFrom: a@x.test"), None, "a second Sender does not fall back to From");
        assert_eq!(pra("Subject: nothing"), None);
        assert_eq!(pra("Resent-From: r@z.test\r\nReceived: from x\r\nResent-From: old@z.test\r\nFrom: a@x.test").as_deref(), Some("r@z.test"), "the topmost Resent block only");
    }

    #[test]
    fn blocked_sender_matching_follows_blockedsenders() {
        let f = SenderFilter {
            blocked_senders: vec!["Bad@Example.org".into()],
            blocked_domains: vec!["blockeddom.example".into()],
            blocked_domain_and_subdomains: vec!["blockedsub.example".into()],
            ..SenderFilter::default()
        };
        // Matches observed on the lab (Get-SenderFilterConfig with the same lists).
        for (addr, want) in [
            ("bad@example.org", true),
            ("other@example.org", false),
            ("u@blockeddom.example", true),
            ("u@a.blockeddom.example", false),
            ("u@blockeddom.example.com", false),
            ("u@blockedsub.example", true),
            ("u@a.b.blockedsub.example", true),
            ("u@notblockedsub.example", false),
            ("", false),
        ] {
            assert_eq!(sender_is_blocked(&f, addr), want, "{addr}");
        }
    }

    #[test]
    fn received_spf_texts() {
        let ip: IpAddr = "198.51.100.243".parse().unwrap();
        // Texts captured from the lab (Fail, None) and the SenderIdAgent source for the others.
        assert_eq!(
            received_spf(Status::Fail, "texch.contoso.com", "tester@example.net", ip, "probe.example.net"),
            "Fail (texch.contoso.com: domain of tester@example.net does not designate 198.51.100.243 as permitted sender) receiver=texch.contoso.com; client-ip=198.51.100.243; helo=probe.example.net;"
        );
        assert_eq!(received_spf(Status::None, "texch.contoso.com", "a@contoso.com", ip, "h"), "None (texch.contoso.com: a@contoso.com does not designate permitted sender hosts)");
        assert!(received_spf(Status::Pass, "r", "a@b", ip, "h").starts_with("Pass (r: domain of a@b designates 198.51.100.243 as permitted sender) receiver=r;"));
        assert_eq!(received_spf(Status::Neutral, "r", "a@b", ip, "h"), "Neutral (r: 198.51.100.243 is neither permitted nor denied by domain of a@b)");
        assert_eq!(received_spf(Status::SoftFail, "r", "a@b", ip, "h"), "SoftFail (r: domain of transitioning a@b discourages use of 198.51.100.243 as permitted sender)");
        assert_eq!(received_spf(Status::PermError, "r", "a@b", ip, "h"), "PermError (r: domain of a@b used an invalid SPF mechanism)");
        assert_eq!(received_spf(Status::TempError, "r", "a@b", ip, "h"), "TempError (r: error in processing during lookup of a@b: DNS timeout)");
    }
}
