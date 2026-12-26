//! `/ecp/Security/JunkEmailConfiguration.svc`: the Block or allow page's data (`JunkEmailConfigurations`).

use super::{Results, executing_identity, fault_if_null, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::Fault;
use ex_directory::shell::Value;

pub const PATH: &str = "/ecp/security/junkemailconfiguration.svc";
const GET: &str = "Get-MailboxJunkEmailConfiguration";
const SET: &str = "Set-MailboxJunkEmailConfiguration";
// `PrincipalPermission` roles of the two methods
const GET_ROLE: &str = "Get-MailboxJunkEmailConfiguration?Identity@R:Self";
const SET_ROLE: &str = "Get-MailboxJunkEmailConfiguration?Identity@R:Self+Set-MailboxJunkEmailConfiguration?Identity@W:Self";

pub async fn call(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let m = ["GetObject", "SetObject"].into_iter().find(|n| n.eq_ignore_ascii_case(method));
    let Some(m) = m else { return Ok(None) };
    let args = parse_args(m, body)?;
    if !host.is_in_role(if m == "GetObject" { GET_ROLE } else { SET_ROLE }) {
        return Err(Fault::denied());
    }
    // `identity = Identity.FromExecutingUserId()`: the identity of the request is never used.
    let id = executing_identity(host).await;
    let ident = crate::ddi::expr::ExprHost::executing_user(host).0;
    let mut r = Results::new("JunkEmailConfiguration");
    if m == "SetObject" {
        let props = args.get("properties").filter(|p| !p.is_null()).ok_or_else(|| fault_if_null("properties"))?;
        let params = set_parameters(&ident, props);
        // the cmdlet runs when the client changed something (`SetObjectProperties.ModifiedParameters`)
        if params.len() > 1 && r.run(host, SET, params).await.is_none() {
            return Ok(Some(r.json()));
        }
    }
    if let Some(objs) = r.run(host, GET, vec![("Identity".to_owned(), Value::Str(ident))]).await
        && let Some(o) = objs.into_iter().next()
    {
        let field = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone());
        let list = |n: &str| match field(n) {
            Some(V::List(l)) => V::List(l),
            Some(V::Str(s)) if !s.is_empty() => V::List(vec![V::Str(s)]),
            _ => V::List(Vec::new()),
        };
        let flag = |n: &str| V::Bool(matches!(field(n), Some(V::Bool(true))));
        // members in the order DataContractJsonSerializer writes them: alphabetical; `Enabled` is `bool.ToJsonString()`
        let members = vec![
            ("BlockedSendersAndDomains".to_owned(), list("BlockedSendersAndDomains")),
            ("ContactsTrusted".to_owned(), flag("ContactsTrusted")),
            ("Enabled".to_owned(), V::Str(if matches!(field("Enabled"), Some(V::Bool(true))) { "true" } else { "false" }.to_owned())),
            ("TrustedListsOnly".to_owned(), flag("TrustedListsOnly")),
            ("TrustedSendersAndDomains".to_owned(), list("TrustedSendersAndDomains")),
        ];
        r.output.push(("JunkEmailConfiguration:ECP".to_owned(), id, members));
    }
    Ok(Some(r.json()))
}

/// The cmdlet parameters of the members of `SetJunkEmailConfiguration` the client sent (`Identity` first).
fn set_parameters(ident: &str, props: &serde_json::Value) -> Vec<(String, Value)> {
    let mut p = vec![("Identity".to_owned(), Value::Str(ident.to_owned()))];
    let Some(o) = props.as_object() else { return p };
    let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v);
    // Enabled: a string; `bool.TryParse` else false
    if let Some(v) = get("Enabled") {
        let on = v.as_str().is_some_and(|s| s.trim().eq_ignore_ascii_case("true"));
        p.push(("Enabled".to_owned(), Value::Bool(on)));
    }
    for n in ["ContactsTrusted", "TrustedListsOnly"] {
        if let Some(v) = get(n) {
            p.push((n.to_owned(), Value::Bool(v.as_bool().unwrap_or(false))));
        }
    }
    for n in ["TrustedSendersAndDomains", "BlockedSendersAndDomains"] {
        if let Some(v) = get(n) {
            // a string[]; null clears (`null` is an empty collection of the property)
            let items: Vec<String> = v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).take(2048).collect()).unwrap_or_default();
            p.push((n.to_owned(), Value::List(items)));
        }
    }
    p
}
