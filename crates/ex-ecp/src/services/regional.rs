//! `/ecp/Customize/RegionalSettings.svc`: the data of the Regional settings page (slice 12d).
//! Not ported: `LocalSession.AddRegionalSettingsToCache`/`UpdateRegionalSettings` and the `mkt` cookie of a changed
//! language (exmail's control panel reads the language from the mailbox on each request), `Util.NotifyOWAUserSettingsChanged`.

use super::{Results, bad_request, executing_identity, fault_if_null, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::Fault;
use ex_directory::shell::Value;

pub const PATH: &str = "/ecp/customize/regionalsettings.svc";

const GET: &str = "Get-MailboxRegionalConfiguration";
const SET: &str = "Set-MailboxRegionalConfiguration";
const CAL: &str = "Get-MailboxCalendarConfiguration";
const GET_ROLE: &str = "Get-MailboxRegionalConfiguration?Identity@R:Self+Get-MailboxCalendarConfiguration?Identity@R:Self";
const SET_ROLE: &str = "Get-MailboxRegionalConfiguration?Identity@R:Self+Get-MailboxCalendarConfiguration?Identity@R:Self+Set-MailboxRegionalConfiguration?Identity@W:Self";
const VERIFY_ROLE: &str = "Get-MailboxRegionalConfiguration?Identity&VerifyDefaultFolderNameLanguage@R:Self";

pub fn is_path(path: &str) -> bool {
    path == PATH
}

pub async fn call(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let Some(m) = ["GetObject", "SetObject"].into_iter().find(|n| n.eq_ignore_ascii_case(method)) else { return Ok(None) };
    let args = parse_args(m, body)?;
    if !host.is_in_role(if m == "GetObject" { GET_ROLE } else { SET_ROLE }) {
        return Err(Fault::denied());
    }
    // `identity = Identity.FromExecutingUserId()`: the identity of the request is never used.
    let id = executing_identity(host).await;
    let ident = host.executing_user().0;
    let mut r = Results::new("RegionalSettingsConfiguration");
    if m == "SetObject" {
        let props = args.get("properties").filter(|p| !p.is_null()).ok_or_else(|| fault_if_null("properties"))?;
        let o = props.as_object().ok_or_else(|| bad_request("SetObject", "The request properties must be an object."))?;
        let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v);
        let mut params = vec![("Identity".to_owned(), Value::Str(ident.clone()))];
        // `WebServiceParameters.this[name] = value` demands the role of the parameter
        let need = |p: &str| -> Result<(), Fault> { if host.is_in_role(&format!("{SET}?{p}@W:Self")) { Ok(()) } else { Err(Fault::denied()) } };
        for (member, param) in [("DateFormat", "DateFormat"), ("Language", "Language"), ("TimeFormat", "TimeFormat"), ("TimeZone", "TimeZone")] {
            let Some(v) = get(member) else { continue };
            let s = match v {
                serde_json::Value::Null => None,
                serde_json::Value::String(s) => Some(s.clone()),
                _ => return Err(bad_request("SetObject", &format!("Member '{member}' of the contract expects a string."))),
            };
            // `SetRegionalSettingsConfiguration.OnDeserialized`: `TimeZone` is only a parameter when it is not empty
            if member == "TimeZone" && s.as_deref().is_none_or(str::is_empty) {
                continue;
            }
            need(param)?;
            params.push((param.to_owned(), s.filter(|s| !s.is_empty()).map_or(Value::Null, Value::Str)));
        }
        if let Some(v) = get("LocalizeDefaultFolderName") {
            need("LocalizeDefaultFolderName")?;
            let b = if v.is_null() { false } else { v.as_bool().ok_or_else(|| bad_request("SetObject", "Member 'LocalizeDefaultFolderName' of the contract expects a boolean."))? };
            params.push(("LocalizeDefaultFolderName".to_owned(), Value::Bool(b)));
        }
        if params.len() > 1 && r.run(host, SET, params).await.is_none() {
            return Ok(Some(r.json()));
        }
    }
    let mut get = vec![("Identity".to_owned(), Value::Str(ident.clone()))];
    if host.is_in_role(VERIFY_ROLE) {
        get.push(("VerifyDefaultFolderNameLanguage".to_owned(), Value::Bool(true)));
    }
    let Some(objs) = r.run(host, GET, get).await else { return Ok(Some(r.json())) };
    if let Some(o) = objs.into_iter().next() {
        let field = |o: &[(String, V)], n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone());
        let text = |o: &[(String, V)], n: &str| field(o, n).map(|v| v.to_text()).unwrap_or_default();
        // `WorkingHoursTimeZone` of the calendar configuration (merged into the same results; a failure stays an error record)
        let work = r.run(host, CAL, vec![("Identity".to_owned(), Value::Str(ident))]).await.and_then(|v| v.into_iter().next()).map(|c| text(&c, "WorkingHoursTimeZone"));
        // members alphabetical (`DataContractJsonSerializer`); `null` when the time zone is not set
        let opt = |s: String| if s.is_empty() { V::Null } else { V::Str(s) };
        let mut members = vec![
            ("DateFormat".to_owned(), opt(text(&o, "DateFormat"))),
            ("DefaultFolderNameMatchingUserLanguage".to_owned(), V::Bool(matches!(field(&o, "DefaultFolderNameMatchingUserLanguage"), Some(V::Bool(true))))),
            ("Language".to_owned(), V::Str(text(&o, "Language"))),
            ("TimeFormat".to_owned(), opt(text(&o, "TimeFormat"))),
            ("TimeZone".to_owned(), opt(text(&o, "TimeZone"))),
        ];
        members.push(("WorkingHoursTimeZone".to_owned(), work.map_or(V::Null, opt)));
        r.output.push(("RegionalSettingsConfiguration:ECP".to_owned(), id, members));
    }
    Ok(Some(r.json()))
}
