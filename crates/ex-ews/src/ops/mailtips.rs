//! GetMailTips and GetServiceConfiguration.
//!
//! The recorded lab answers for recipients are the ones of OWA's
//! `GetMailTips` (`ex-owa/src/mailtips.rs`).

use super::misc::single;
use crate::{
    Ctx, Ver,
    error::{EwsError, R},
    xml::{NS_T, Node, Out},
};
use chrono::{DateTime, SecondsFormat, Utc};
use ex_directory::{Recipient, SenderContext, Snapshot};
use ex_pim::{Oof, OofState};

/// `MailTipsConfiguration.MaxRecipientsPerGetMailTipsCall`.
const MAX_RECIPIENTS: usize = 50;
/// `MailTipsConfiguration.MailTipsLargeAudienceCap`.
const LARGE_AUDIENCE_CAP: u32 = 1000;
/// A size limit as a MailTip carries it: bytes, `Int32.MaxValue` when unlimited.
pub fn tip_size(limit: Option<u64>) -> u64 {
    limit.map_or(i32::MAX as u64, |n| n.min(i32::MAX as u64))
}

// `MailTipTypes` flags.
const OUT_OF_OFFICE: u32 = 0x2;
const MAILBOX_FULL: u32 = 0x4;
const CUSTOM: u32 = 0x8;
const EXTERNAL_COUNT: u32 = 0x10;
const TOTAL_COUNT: u32 = 0x20;
const MAX_SIZE: u32 = 0x40;
const DELIVERY_RESTRICTED: u32 = 0x80;
const MODERATED: u32 = 0x100;
const INVALID: u32 = 0x200;
const SCOPE: u32 = 0x400;
const PREFER_ACCESSIBLE: u32 = 0x2000;
/// `All` is `(MailTipTypes)16382` (GetMailTips.GetParameters).
const ALL: u32 = 16382;

/// `ScopeTypes`: an address of the organization is Internal, one outside it External | ExternalNonPartner.
const SCOPE_INTERNAL: u32 = 2;
const SCOPE_EXTERNAL: u32 = 20;

fn tip_bit(name: &str) -> Option<u32> {
    Some(match name {
        "All" => ALL,
        "OutOfOfficeMessage" => OUT_OF_OFFICE,
        "MailboxFullStatus" => MAILBOX_FULL,
        "CustomMailTip" => CUSTOM,
        "ExternalMemberCount" => EXTERNAL_COUNT,
        "TotalMemberCount" => TOTAL_COUNT,
        "MaxMessageSize" => MAX_SIZE,
        "DeliveryRestriction" => DELIVERY_RESTRICTED,
        "ModerationStatus" => MODERATED,
        "InvalidRecipient" => INVALID,
        "Scope" => SCOPE,
        "RecipientSuggestions" => 0x800,
        "PreferAccessibleContent" => PREFER_ACCESSIBLE,
        _ => return None,
    })
}

/// `ErrorMailTipsDisabled` (`CoreResources.IDs.ErrorMailTipsDisabled`).
const MAIL_TIPS_DISABLED: &str = "MailTips aren't available for your organization.";

fn invalid_argument(text: &str) -> EwsError {
    EwsError::msg("ErrorInvalidArgument", text)
}

fn is_smtp(routing: &str) -> bool {
    routing.is_empty() || routing.eq_ignore_ascii_case("smtp")
}

/// What one requested address is, for the tips.
enum Target {
    Mailbox(ex_directory::AccountInfo),
    Group(ex_store::Group),
    /// A directory object of the organization without a mailbox (public folder).
    Other,
    /// A mail contact or mail user of the directory.
    Contact(ex_directory::Target),
    /// An address of another organization.
    External,
    /// An address of an accepted domain that no recipient has.
    Invalid,
}

fn target_of(ctx: &Ctx, snap: &Snapshot, address: &str) -> Target {
    match snap.resolve(address) {
        Some(Recipient::Mailbox(a)) => Target::Mailbox(a),
        Some(Recipient::Group(g)) => Target::Group(g),
        Some(Recipient::PublicFolder { .. }) => Target::Other,
        Some(Recipient::Contact { id, .. }) => Target::Contact(ex_directory::Target::Contact(id)),
        None => {
            let domain = address.rsplit_once('@').map_or("", |(_, d)| d);
            if ctx.state.accepted_domains().is_authoritative(domain) { Target::Invalid } else { Target::External }
        }
    }
}

/// A fragment with no markup is put in a `div` block (`TextToHtml`-style); markup is kept as it is.
fn make_safe_html(message: &str) -> String {
    let t = message.trim();
    if t.is_empty() {
        return String::new();
    }
    if t.contains('<') {
        return t.to_owned();
    }
    let mut out = String::with_capacity(t.len() + 11);
    out.push_str("<div>");
    for c in t.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out.push_str("</div>");
    out
}

/// The out-of-office element of a mailbox: the internal reply while it is in force.
fn write_oof(o: &mut Out, oof: &Oof, now: DateTime<Utc>) {
    o.start("t:OutOfOffice", &[]);
    let active = oof.state != OofState::Disabled && oof.is_active(now) && !oof.internal_reply.trim().is_empty();
    o.start("t:ReplyBody", &[]);
    // The reply is made safe as HTML (`MailTipsUtility.MakeSafeHtml`), which wraps a plain text
    // fragment in a `div` (lab: "in" is answered as "<div>in</div>").
    let message = if active { make_safe_html(&oof.internal_reply) } else { String::new() };
    o.el("t:Message", &message);
    o.end("t:ReplyBody");
    if active
        && oof.state == OofState::Scheduled
        && let (Some(s), Some(e)) = (oof.start, oof.end)
    {
        o.start("t:Duration", &[]);
        o.el("t:StartTime", &s.to_rfc3339_opts(SecondsFormat::Secs, true));
        o.el("t:EndTime", &e.to_rfc3339_opts(SecondsFormat::Secs, true));
        o.end("t:Duration");
    }
    o.end("t:OutOfOffice");
}

/// The `MailTips` element as the lab writes it: every `t:` child of the element declares the types namespace (the node
/// was made from separately serialized parts), and with `outer` the empty elements are `<x />` (`XmlNode.OuterXml`).
fn mail_tips_xml(xml: &str, outer: bool) -> String {
    let mut out = String::with_capacity(xml.len() + 256);
    let mut depth = 0usize;
    let mut rest = xml;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(end) = rest.find('>') else { break };
        let tag = &rest[..=end];
        rest = &rest[end + 1..];
        if tag.starts_with("</") {
            depth = depth.saturating_sub(1);
            out.push_str(tag);
            continue;
        }
        let mut empty = tag.ends_with("/>");
        let body = tag.trim_start_matches('<').trim_end_matches('>').trim_end_matches('/');
        let (name, attrs) = body.split_once(' ').map_or((body, ""), |(n, a)| (n, a));
        out.push('<');
        out.push_str(name);
        if !attrs.is_empty() {
            out.push(' ');
            out.push_str(attrs.trim_end());
        }
        if depth == 1 && name.starts_with("t:") {
            out.push_str(&format!(" xmlns:t=\"{NS_T}\""));
        }
        // `<x></x>` is an empty element as well.
        let close = format!("</{name}>");
        if !empty && rest.starts_with(&close) {
            rest = &rest[close.len()..];
            empty = true;
        }
        if empty {
            out.push_str(if outer { " />" } else { "/>" });
        } else {
            out.push('>');
            depth += 1;
        }
    }
    out.push_str(rest);
    out
}

/// One recipient's `MailTips` (`GetMailTips.PopulateMailTipsElement`: the tips in the order of the element, only
/// those requested and available for the kind of recipient).
async fn write_mail_tips(ctx: &Ctx, snap: &Snapshot, sender: SenderContext, rcpt: (&str, &str, &str), want: u32, org: &ex_store::MailTipsOrg, o: &mut Out) {
    let (name, routing, address) = rcpt;
    let target = target_of(ctx, snap, address);
    o.start("m:MailTips", &[("xmlns:m", crate::xml::NS_M)]);
    o.start("t:RecipientAddress", &[]);
    o.el("t:Name", name);
    if !address.is_empty() {
        o.el("t:EmailAddress", address);
    }
    let routing = if is_smtp(routing) { "smtp" } else { routing };
    o.el("t:RoutingType", routing);
    o.end("t:RecipientAddress");
    // Every tip a local query can answer is answered: nothing stays pending.
    o.el("t:PendingMailTips", "");
    // A recipient found in the directory (a mail contact too) is "resolved" (`EvaluateResolved`); the others are `EvaluateNonResolved`.
    let internal = !matches!(target, Target::External);
    let culture = request_culture(ctx).await;
    // The recorded lab answer: out of office, mailbox full and custom tip exist for mailboxes (and what is treated like one).
    let has_mailbox_tips = matches!(target, Target::Mailbox(_) | Target::Other);
    let mailbox = match &target {
        Target::Mailbox(a) => Some(a),
        _ => None,
    };
    let sourced = org.mailbox_sourced_tips_enabled;
    if want & OUT_OF_OFFICE != 0 && has_mailbox_tips {
        match mailbox.filter(|_| sourced) {
            Some(a) => {
                if let Ok(oof) = Oof::load(ctx.store(), a.id).await {
                    write_oof(o, &oof, Utc::now());
                }
            }
            None => write_oof(o, &Oof::default(), Utc::now()),
        }
    }
    if want & MAILBOX_FULL != 0 && has_mailbox_tips {
        // The used size reached ProhibitSendReceive.
        let full = match mailbox.filter(|_| sourced) {
            Some(a) => match ctx.store().check_storage_shutoff(a.id).await {
                Ok(()) => Some(false),
                Err(ex_store::Error::QuotaExceeded(_)) => Some(true),
                Err(_) => None,
            },
            None => Some(false),
        };
        if let Some(f) = full {
            o.bool_el("t:MailboxFull", f);
        }
    }
    let restricted = match &target {
        Target::Group(g) => snap.check_group_delivery(g.id, sender).is_err(),
        Target::Mailbox(a) => snap.check_mailbox_delivery(a.id, sender).is_err(),
        _ => false,
    };
    if want & CUSTOM != 0 && !matches!(target, Target::External | Target::Invalid) {
        let t = match &target {
            Target::Mailbox(a) => snap.facts(ex_directory::Target::Account(a.id)),
            Target::Group(g) => snap.facts(ex_directory::Target::Group(g.id)),
            Target::Contact(t) => snap.facts(*t),
            _ => None,
        };
        let tip = if restricted { None } else { t.and_then(|f| ex_directory::mailtip::custom_mail_tip(&f.attrs, &culture)) };
        o.el("t:CustomMailTip", &tip.unwrap_or_default());
    }
    let (total, external) = match &target {
        Target::Group(g) if org.group_metrics_enabled => {
            let e = snap.expand_group(g.id);
            ((e.accounts.len() + e.contacts.len()) as u32, Some(e.contacts.len() as u32))
        }
        Target::Group(_) | Target::Mailbox(_) | Target::Other | Target::Invalid => (1, Some(0)),
        // A mail contact or an address outside the organization is one external recipient.
        Target::Contact(_) | Target::External => (1, Some(1)),
    };
    if want & TOTAL_COUNT != 0 {
        o.el("t:TotalMemberCount", &total.to_string());
    }
    if want & EXTERNAL_COUNT != 0
        && org.external_recipients_tips_enabled
        && let Some(n) = external
    {
        o.el("t:ExternalMemberCount", &n.to_string());
    }
    if want & MAX_SIZE != 0 && !matches!(target, Target::External | Target::Invalid) && !restricted {
        // The organization's `MaxReceiveSize`, the recipient's own first.
        let own = match &target {
            Target::Mailbox(a) => snap.mailbox_limits(a.id).max_receive,
            _ => None,
        };
        let size = own.or(ex_directory::transport::config::load(ctx.store()).await.ok().and_then(|c| c.max_receive_size));
        o.el("t:MaxMessageSize", &tip_size(size).to_string());
    }
    if want & DELIVERY_RESTRICTED != 0 && internal {
        // The recipient's delivery restrictions (accept / reject lists, require sender authentication).
        o.bool_el("t:DeliveryRestricted", restricted);
    }
    if want & MODERATED != 0 && internal {
        o.bool_el("t:IsModerated", false);
    }
    if want & INVALID != 0 {
        o.bool_el("t:InvalidRecipient", matches!(target, Target::Invalid));
    }
    if want & SCOPE != 0 {
        // By the domain of the address (an internal accepted domain), whatever the recipient is.
        let domain = address.rsplit_once('@').map_or("", |(_, d)| d);
        let internal_domain = ctx.state.accepted_domains().best_match(domain).is_some_and(|e| e.is_internal());
        o.el("t:Scope", &(if internal_domain { SCOPE_INTERNAL } else { SCOPE_EXTERNAL }).to_string());
    }
    // Only for RequestVersion >= V2016_11_07 (`PopulateMailTipsElement`).
    if want & PREFER_ACCESSIBLE != 0 && ctx.ver >= Ver::V2016_11_07 && matches!(target, Target::Mailbox(_)) {
        o.bool_el("t:PreferAccessibleContent", false);
    }
    o.end("m:MailTips");
}

/// The culture the custom tip is chosen for: the `MailboxCulture` header, else the caller's culture, else the invariant one.
async fn request_culture(ctx: &Ctx) -> String {
    if let Some(c) = &ctx.culture {
        return c.clone();
    }
    ctx.store().get_config(ctx.caller.id, "owa.culture").await.ok().flatten().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

fn parse_mailbox(n: &Node) -> (String, String, String) {
    let t = |name: &str| n.t_text(name).unwrap_or_default().to_owned();
    (t("Name"), t("RoutingType"), t("EmailAddress"))
}

pub async fn get_mail_tips(ctx: &Ctx, req: &Node) -> R<String> {
    // A tip name outside `MailTipTypes` fails schema validation (a fault), before the command runs.
    let mut want = 0u32;
    for token in req.m("MailTipsRequested").map(|n| n.text.as_str()).unwrap_or_default().split_whitespace() {
        want |= tip_bit(token).ok_or_else(|| EwsError::msg("ErrorSchemaValidation", format!("The request failed schema validation: '{token}' is not a valid MailTipTypes value.")))?;
    }
    let r: R<String> = async {
        let recipients: Vec<&Node> = req.m("Recipients").map(|r| r.children.iter().filter(|c| c.ns == NS_T && c.name == "Mailbox").collect()).unwrap_or_default();
        if recipients.is_empty() {
            return Err(invalid_argument("The Recipients array must not be empty."));
        }
        if recipients.len() > MAX_RECIPIENTS {
            return Err(invalid_argument("There are too many recipients."));
        }
        let org = ctx.store().mailtips_org().await.map_err(|e| EwsError::msg("ErrorInternalServerError", e.to_string()))?;
        if !org.all_tips_enabled {
            return Err(EwsError::msg("ErrorMailTipsDisabled", MAIL_TIPS_DISABLED));
        }
        let snap = ctx.snapshot().await?;
        let sending_as = req.m("SendingAs").and_then(|s| s.t_text("EmailAddress")).unwrap_or_default();
        let account = snap.account_for_address(sending_as).or(Some(ctx.caller.id));
        let sender = SenderContext { account, authenticated: true, ..Default::default() };
        let mut o = Out::new();
        o.start("m:ResponseMessages", &[]);
        for n in recipients {
            let (name, routing, address) = parse_mailbox(n);
            let mut tips = Out::new();
            write_mail_tips(ctx, &snap, sender, (&name, &routing, &address), want, &org, &mut tips).await;
            let tips = tips.finish();
            o.start("m:MailTipsResponseMessageType", &[("ResponseClass", "Success")]);
            o.el("m:MessageText", &mail_tips_xml(&tips, true));
            o.el("m:ResponseCode", "NoError");
            o.raw(&mail_tips_xml(&tips, false));
            o.end("m:MailTipsResponseMessageType");
        }
        o.end("m:ResponseMessages");
        Ok(o.finish())
    }
    .await;
    Ok(single("GetMailTips", r))
}

// ------------------------------------------------------------------ GetServiceConfiguration

#[derive(Default)]
struct Wanted {
    mail_tips: bool,
    unified_messaging: bool,
    protection_rules: bool,
    policy_nudges: bool,
    sharepoint: bool,
    office_integration: bool,
}

fn domains(o: &mut Out, ctx: &Ctx, only: Option<&str>) {
    o.start("t:InternalDomains", &[]);
    // The accepted domains of the organization that are internal (`AcceptedDomainEntry.IsInternal`, not ExternalRelay), the default first.
    let set = ctx.state.accepted_domains();
    for d in set.names() {
        let Some(e) = set.best_match(&d).filter(|e| e.is_internal()) else { continue };
        if only.is_some_and(|x| !x.eq_ignore_ascii_case(&d)) {
            continue;
        }
        o.empty("t:Domain", &[("Name", &d), ("IncludeSubdomains", if e.includes_subdomains() { "true" } else { "false" })]);
    }
    o.end("t:InternalDomains");
}

/// `HasChangedVisitor15` reports a change when the client sent no list (a `PolicyNudgeRules` or
/// `ClassificationDefinitions` element without entries deserializes to a null list) or an entry the server does not have,
/// so with empty server lists the answer is always "changed": both elements carry `apply="True"` and, having no
/// content, a single space (`PolicyNudgeConfigurationUtils.MarkElementAsApply`). `ClassificationDefinitions` is a child
/// of the configuration element itself (`Visit(ClassificationItems15)` appends to the stack's top element), not of a
/// `ClassificationItems` element. A stock Exchange would also send its built-in classification rule packages here.
fn policy_nudges() -> String {
    let mut o = Out::new();
    o.start("m:PolicyNudgeRulesConfiguration", &[]);
    o.el_attrs("PolicyNudgeRules", &[("apply", "True")], " ");
    o.el_attrs("ClassificationDefinitions", &[("apply", "True")], " ");
    o.end("m:PolicyNudgeRulesConfiguration");
    o.finish()
}

/// Who the MailTips / protection rules configuration is read for.
fn actor(ctx: &Ctx, snap: &Snapshot, req: &Node) -> R<ex_directory::AccountInfo> {
    let a = req.m("ActingAs").ok_or_else(|| invalid_argument("The ActingAs parameter is required to determine the requested configuration when retrieving any non-Unified Messaging configuration. Also note that you can't retrieve UnifiedMessagingConfiguration along with other configurations in the same call."))?;
    let routing = a.t_text("RoutingType").unwrap_or_default();
    let address = a.t_text("EmailAddress").unwrap_or_default();
    if routing.is_empty() {
        return Err(invalid_argument("The ActingAs parameter must include a routing type."));
    }
    if address.is_empty() {
        return Err(invalid_argument("The ActingAs parameter must include an e-mail address."));
    }
    let valid = routing.eq_ignore_ascii_case("smtp") && address.split_once('@').is_some_and(|(l, d)| !l.is_empty() && !d.is_empty() && !address.contains(char::is_whitespace));
    if !valid {
        return Err(invalid_argument("The ActingAs parameter must be a valid e-mail address."));
    }
    let _ = ctx;
    match snap.resolve(address) {
        Some(Recipient::Mailbox(a)) => Ok(a),
        _ => Err(invalid_argument("The ActingAs parameter does not match a user in the directory.")),
    }
}

pub async fn get_service_configuration(ctx: &Ctx, req: &Node) -> R<String> {
    let r: R<String> = async {
        let mut want = Wanted::default();
        let names: Vec<&str> = req.m("RequestedConfiguration").map(|r| r.children.iter().filter(|c| c.name == "ConfigurationName").map(|c| c.trimmed()).collect()).unwrap_or_default();
        if names.is_empty() {
            return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the element RequestedConfiguration is missing."));
        }
        for n in names {
            // A name the enumeration does not define is rejected; SharePointURLs needs V2015_10_05.
            match n {
                "MailTips" => want.mail_tips = true,
                "UnifiedMessagingConfiguration" => want.unified_messaging = true,
                "ProtectionRules" => want.protection_rules = true,
                "PolicyNudges" => want.policy_nudges = true,
                "SharePointURLs" if ctx.ver >= Ver::V2015_10_05 => want.sharepoint = true,
                "OfficeIntegrationConfiguration" => want.office_integration = true,
                _ => return Err(invalid_argument("The organization configuration type isn't supported.")),
            }
        }
        if want.unified_messaging && req.m("ActingAs").is_some() {
            return Err(invalid_argument("The ActingAs parameter must not be specified when retrieving UnifiedMessagingConfiguration."));
        }
        let mut acting: Option<ex_directory::AccountInfo> = None;
        if want.mail_tips || want.protection_rules || want.policy_nudges {
            let snap = ctx.snapshot().await?;
            acting = Some(actor(ctx, &snap, req)?);
        }
        let mut nudges = None;
        if want.policy_nudges {
            if !req.m("ConfigurationRequestDetails").is_some_and(|d| d.children.iter().any(|c| c.name == "PolicyNudges")) {
                return Err(EwsError::msg("ErrorInternalServerError", "An internal server error occurred. Try again later."));
            }
            nudges = Some(policy_nudges());
        }
        let mut o = Out::new();
        o.start("m:ResponseMessages", &[]);
        o.start("m:ServiceConfigurationResponseMessageType", &[("ResponseClass", "Success")]);
        o.el("m:ResponseCode", "NoError");
        // The elements follow the order `InternalExecute` collects them in.
        if want.sharepoint {
            o.start("m:SharePointURLsConfiguration", &[]);
            o.el("t:ExternalSPMySiteHostURL", "");
            o.el("t:InternalSPMySiteHostURL", "");
            o.end("m:SharePointURLsConfiguration");
        }
        if want.mail_tips {
            o.start("m:MailTipsConfiguration", &[]);
            let org = ctx.store().mailtips_org().await.map_err(|e| EwsError::msg("ErrorInternalServerError", e.to_string()))?;
            o.bool_el("t:MailTipsEnabled", org.all_tips_enabled);
            o.el("t:MaxRecipientsPerGetMailTipsRequest", &MAX_RECIPIENTS.to_string());
            // The organization's `MaxSendSize`, the sender's own first.
            let own = ctx.snapshot().await?.mailbox_limits(ctx.caller.id).max_send;
            let size = own.or(ex_directory::transport::config::load(ctx.store()).await?.max_send_size);
            o.el("t:MaxMessageSize", &tip_size(size).to_string());
            o.el("t:LargeAudienceThreshold", &org.large_audience_threshold.to_string());
            o.bool_el("t:ShowExternalRecipientCount", org.external_recipients_tips_enabled);
            domains(&mut o, ctx, None);
            if ctx.ver >= Ver::EXCHANGE2012 {
                o.bool_el("t:PolicyTipsEnabled", false);
                o.el("t:LargeAudienceCap", &LARGE_AUDIENCE_CAP.to_string());
            }
            o.end("m:MailTipsConfiguration");
        }
        if want.unified_messaging {
            // The mailbox is not UM enabled (`UMClientCommon.IsUMEnabled`).
            o.start("m:UnifiedMessagingConfiguration", &[]);
            o.bool_el("t:UmEnabled", false);
            o.el("t:PlayOnPhoneDialString", "");
            o.bool_el("t:PlayOnPhoneEnabled", false);
            o.end("m:UnifiedMessagingConfiguration");
        }
        if want.protection_rules {
            // No rules: only the domain of the acting user is listed.
            o.start("m:ProtectionRulesConfiguration", &[("RefreshInterval", "24")]);
            o.empty("t:Rules", &[]);
            let domain = acting.as_ref().and_then(|a| a.address.rsplit_once('@').map(|(_, d)| d.to_owned()));
            domains(&mut o, ctx, domain.as_deref());
            o.end("m:ProtectionRulesConfiguration");
        }
        if let Some(x) = nudges {
            o.raw(&x);
        }
        // `OfficeIntegrationConfiguration` is only sent when the OWA settings say so (they do not on a server
        // without Office integration), so nothing is written for it.
        let _ = want.office_integration;
        o.end("m:ServiceConfigurationResponseMessageType");
        o.end("m:ResponseMessages");
        Ok(o.finish())
    }
    .await;
    Ok(single("GetServiceConfiguration", r))
}
