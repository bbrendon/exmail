//! `GetMailTips` of OWA's JSON service: what the compose form asks for each recipient it has (the "recipient is
//! invalid", "mailbox full", "out of office" bars). Recorded on the lab: the answer is a `ResponseMessages` list with one
//! entry per recipient whose `MessageText` holds the `MailTips` element as XML text (the data contract carries it as an
//! `XmlElement`); the tips that exist for the kind of recipient are written in the order of the `MailTips` class.

use ex_directory::{Recipient, Target};
use ex_http::AppState;
use serde_json::{Value, json};

const T: &str = "http://schemas.microsoft.com/exchange/services/2006/types";
const M: &str = "http://schemas.microsoft.com/exchange/services/2006/messages";

/// `MailTipsScope` as recorded: a recipient of this organization is 2, one outside it 20.
const SCOPE_INTERNAL: u32 = 2;
const SCOPE_EXTERNAL: u32 = 20;


fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn tip(name: &str, inner: &str) -> String {
    if inner.is_empty() { format!("<t:{name} xmlns:t=\"{T}\" />") } else { format!("<t:{name} xmlns:t=\"{T}\">{inner}</t:{name}>") }
}

#[derive(Clone, Copy)]
enum Kind {
    /// A mailbox (also groups and public folders, whose tips are not recorded: they get the mailbox's).
    Mailbox,
    /// An address of an accepted domain that no recipient has.
    Invalid,
    /// An address of another organization (or an external contact).
    External,
}

/// One recipient's `MailTips` element. `requested` is the request's `MailTipsRequested`: 0 asks for no tip (only the address
/// and `PendingMailTips` are written), any other value for all of them (1 is `All`).
fn mail_tips(address: &str, kind: Kind, requested: i64, custom: Option<&str>, org: &ex_store::MailTipsOrg, max_size: u64) -> String {
    let mut x = format!(
        "<m:MailTips xmlns:m=\"{M}\"><t:RecipientAddress xmlns:t=\"{T}\"><t:Name /><t:EmailAddress>{}</t:EmailAddress><t:RoutingType>smtp</t:RoutingType></t:RecipientAddress>",
        esc(address)
    );
    x.push_str(&tip("PendingMailTips", ""));
    if requested != 0 {
        let internal = !matches!(kind, Kind::External);
        let mailbox = matches!(kind, Kind::Mailbox);
        // OWA's answer carries no stored out-of-office text or full flag: `MailTipsMailboxSourcedTipsEnabled` changes nothing in it.
        let _ = org;
        if mailbox {
            x.push_str(&tip("OutOfOffice", "<t:ReplyBody><t:Message /></t:ReplyBody>"));
            x.push_str(&tip("MailboxFull", "false"));
        }
        if let Some(c) = custom {
            x.push_str(&tip("CustomMailTip", &esc(c)));
        }
        x.push_str(&tip("TotalMemberCount", "1"));
        if mailbox {
            x.push_str(&tip("MaxMessageSize", &max_size.to_string()));
        }
        if internal {
            x.push_str(&tip("DeliveryRestricted", "false"));
            x.push_str(&tip("IsModerated", "false"));
        }
        x.push_str(&tip("InvalidRecipient", if matches!(kind, Kind::Invalid) { "true" } else { "false" }));
        x.push_str(&tip("Scope", &(if internal { SCOPE_INTERNAL } else { SCOPE_EXTERNAL }).to_string()));
        if mailbox {
            x.push_str(&tip("PreferAccessibleContent", "false"));
        }
    }
    x.push_str("</m:MailTips>");
    x
}

/// The custom tip of the recipient `address` for `culture` (`Some("")` when it is a recipient without one).
fn custom_of(snap: &ex_directory::Snapshot, address: &str, culture: &str) -> Option<String> {
    let t = match snap.resolve(address)? {
        Recipient::Mailbox(a) => Target::Account(a.id),
        Recipient::Group(g) => Target::Group(g.id),
        Recipient::Contact { id, .. } => Target::Contact(id),
        Recipient::PublicFolder { .. } => return Some(String::new()),
    };
    let attrs = snap.facts(t)?.attrs;
    Some(ex_directory::mailtip::custom_mail_tip(&attrs, culture).unwrap_or_default())
}

fn kind_of(state: &AppState, snap: &ex_directory::Snapshot, address: &str) -> Kind {
    match snap.resolve(address) {
        Some(Recipient::Contact { .. }) => Kind::External,
        Some(_) => Kind::Mailbox,
        None => {
            let domain = address.rsplit_once('@').map_or("", |(_, d)| d);
            if state.accepted_domains().is_authoritative(domain) { Kind::Invalid } else { Kind::External }
        }
    }
}

/// `GetMailTips`: the request is `{Header, Body: {SendingAs, Recipients[], MailTipsRequested}}`; `None` when it has no recipient list.
pub async fn get_mail_tips(state: &AppState, acct: &ex_store::Account, req: &Value) -> Option<Value> {
    let body = req.get("Body")?;
    let recipients = body.get("Recipients")?.as_array()?;
    let requested = body.get("MailTipsRequested").and_then(Value::as_i64).unwrap_or(0);
    let snap = ex_http::directory(state).snapshot().await.ok()?;
    let org = state.store.mailtips_org().await.ok()?;
    if !org.all_tips_enabled {
        return Some(json!({
            "Header": {"ServerVersionInfo": {"MajorVersion": 15, "MinorVersion": 2, "MajorBuildNumber": 2562, "MinorBuildNumber": 57, "Version": "V2017_08_18"}},
            "Body": {"ResponseCode": "ErrorMailTipsDisabled", "ResponseClass": "Error", "MessageText": "MailTips aren't available for your organization."}
        }));
    }
    let org_receive = ex_directory::transport::config::load(&state.store).await.ok()?.max_receive_size;
    let culture = state.store.get_config(acct.id, "owa.culture").await.ok().flatten().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    let messages: Vec<Value> = recipients
        .iter()
        .map(|r| {
            let addr = r.get("EmailAddress").and_then(Value::as_str).unwrap_or("");
            let custom = if requested == 0 { None } else { custom_of(&snap, addr, &culture) };
            // The recipient's `MaxReceiveSize`, else the organization's.
            let own = match snap.resolve(addr) {
                Some(Recipient::Mailbox(a)) => snap.mailbox_limits(a.id).max_receive,
                _ => None,
            };
            let max_size = ex_ews::tip_size(own.or(org_receive));
            json!({"MessageText": mail_tips(addr, kind_of(state, &snap, addr), requested, custom.as_deref(), &org, max_size), "ResponseCode": "NoError", "ResponseClass": "Success"})
        })
        .collect();
    Some(json!({
        "Header": {"ServerVersionInfo": {"MajorVersion": 15, "MinorVersion": 2, "MajorBuildNumber": 2562, "MinorBuildNumber": 57, "Version": "V2017_08_18"}},
        "Body": {"ResponseCode": "NoError", "ResponseClass": "Success", "ResponseMessages": messages}
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tips_follow_the_recorded_order() {
        let x = mail_tips("a@b.test", Kind::Mailbox, 1, Some(""), &ex_store::MailTipsOrg::default(), 0);
        let order = [
            "PendingMailTips", "OutOfOffice", "MailboxFull", "CustomMailTip", "TotalMemberCount", "MaxMessageSize", "DeliveryRestricted", "IsModerated",
            "InvalidRecipient", "Scope", "PreferAccessibleContent",
        ];
        let pos: Vec<usize> = order.iter().map(|n| x.find(&format!("<t:{n} ")).unwrap_or_else(|| panic!("{n} missing"))).collect();
        assert!(pos.windows(2).all(|w| w[0] < w[1]), "{x}");
        assert!(mail_tips("x@y.test", Kind::External, 1, None, &ex_store::MailTipsOrg::default(), 0).contains(">20</t:Scope>"));
        assert!(mail_tips("x@y.test", Kind::Invalid, 1, None, &ex_store::MailTipsOrg::default(), 0).contains(">true</t:InvalidRecipient>"));
        assert!(!mail_tips("x@y.test", Kind::Mailbox, 0, None, &ex_store::MailTipsOrg::default(), 0).contains("Scope"));
    }

    #[test]
    fn addresses_are_escaped() {
        assert!(mail_tips("a<b>&c@d", Kind::External, 0, None, &ex_store::MailTipsOrg::default(), 0).contains("a&lt;b&gt;&amp;c@d"));
    }
}
