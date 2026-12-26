//! `/ecp/Organize/AutomaticReplies.svc`: the Automatic replies page's data (`AutomaticReplies`).

use super::{Results, executing_identity, fault_if_null, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::Fault;
use chrono::{DateTime, Duration, NaiveDateTime, Timelike, Utc};
use ex_directory::shell::Value;

pub const PATH: &str = "/ecp/organize/automaticreplies.svc";
const GET: &str = "Get-MailboxAutoReplyConfiguration";
const SET: &str = "Set-MailboxAutoReplyConfiguration";
const GET_ROLE: &str = "Get-MailboxAutoReplyConfiguration?Identity@R:Self";
const SET_ROLE: &str = "Get-MailboxAutoReplyConfiguration?Identity@R:Self+Set-MailboxAutoReplyConfiguration?Identity@W:Self";
const FORMAT: &str = "%Y/%m/%d %H:%M:%S";

pub async fn call(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let m = ["GetObject", "SetObject"].into_iter().find(|n| n.eq_ignore_ascii_case(method));
    let Some(m) = m else { return Ok(None) };
    let args = parse_args(m, body)?;
    if !host.is_in_role(if m == "GetObject" { GET_ROLE } else { SET_ROLE }) {
        return Err(Fault::denied());
    }
    // `identity = Identity.FromExecutingUserId()`
    let id = executing_identity(host).await;
    let ident = host.executing_user().0;
    let zone = host.time_zone().await.and_then(|z| ex_cal::Zone::resolve(&z)).unwrap_or_else(ex_cal::Zone::utc);
    let mut r = Results::new("AutoReplyConfiguration");
    if m == "SetObject" {
        let props = args.get("properties").filter(|p| !p.is_null()).ok_or_else(|| fault_if_null("properties"))?;
        let params = set_parameters(&ident, props, &zone);
        if params.len() > 1 && r.run(host, SET, params).await.is_none() {
            return Ok(Some(r.json()));
        }
    }
    if let Some(objs) = r.run(host, GET, vec![("Identity".to_owned(), Value::Str(ident))]).await
        && let Some(o) = objs.into_iter().next()
    {
        let field = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.to_text()).unwrap_or_default();
        let state = field("AutoReplyState");
        let audience = field("ExternalAudience");
        let now = Utc::now();
        // The cmdlet shows no window while the replies are off (lab): the page starts with now (to the hour) and a day.
        let default_start = now.with_minute(0).and_then(|t| t.with_second(0)).and_then(|t| t.with_nanosecond(0)).unwrap_or(now);
        let shown = |v: String, fallback: DateTime<Utc>, state: &str| {
            let t = if state.eq_ignore_ascii_case("Disabled") { None } else { parse_shell_time(&v) };
            zone.to_local(t.unwrap_or(fallback)).format(FORMAT).to_string()
        };
        let members = vec![
            ("AutoReplyStateDisabled".to_owned(), V::Str(if state.eq_ignore_ascii_case("Disabled") { "true" } else { "false" }.to_owned())),
            ("AutoReplyStateScheduled".to_owned(), V::Bool(state.eq_ignore_ascii_case("Scheduled"))),
            ("EndTime".to_owned(), V::Str(shown(field("EndTime"), default_start + Duration::days(1), &state))),
            ("ExternalAudience".to_owned(), V::Bool(!audience.eq_ignore_ascii_case("None"))),
            ("ExternalAudienceKnownOnly".to_owned(), V::Str(if audience.eq_ignore_ascii_case("Known") { "true" } else { "false" }.to_owned())),
            ("ExternalMessage".to_owned(), V::Str(sanitize_html(&field("ExternalMessage")))),
            ("InternalMessage".to_owned(), V::Str(sanitize_html(&field("InternalMessage")))),
            ("StartTime".to_owned(), V::Str(shown(field("StartTime"), default_start, &state))),
        ];
        r.output.push(("AutoReplyConfiguration:ECP".to_owned(), id, members));
    }
    Ok(Some(r.json()))
}

/// The shell's `DateTime` text (`M/d/yyyy h:mm:ss tt`, the server's local time is UTC); the minimum value is "not set".
fn parse_shell_time(s: &str) -> Option<DateTime<Utc>> {
    let n = NaiveDateTime::parse_from_str(s.trim(), "%m/%d/%Y %I:%M:%S %p").ok()?;
    (n.and_utc().timestamp() > 0).then(|| n.and_utc())
}

pub(super) use ex_directory::texthtml::sanitize_html;

/// The cmdlet parameters of the members the client sent (`SetAutoReplyConfiguration.OnDeserialized`); `Identity` first.
fn set_parameters(ident: &str, props: &serde_json::Value, zone: &ex_cal::Zone) -> Vec<(String, Value)> {
    let mut p = vec![("Identity".to_owned(), Value::Str(ident.to_owned()))];
    let Some(o) = props.as_object() else { return p };
    let get = |n: &str| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v);
    let text = |n: &str| get(n).and_then(|v| v.as_str()).map(str::to_owned);
    let flag = |s: &str| match s.trim().to_ascii_lowercase().as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    };
    let scheduled = get("AutoReplyStateScheduled").and_then(serde_json::Value::as_bool).unwrap_or(false);
    if let Some(disabled) = text("AutoReplyStateDisabled").as_deref().and_then(flag) {
        let state = if disabled { "Disabled" } else if scheduled { "Scheduled" } else { "Enabled" };
        p.push(("AutoReplyState".to_owned(), Value::Str(state.to_owned())));
    }
    let known_only = text("ExternalAudienceKnownOnly").filter(|s| !s.trim().is_empty()).as_deref().and_then(flag);
    if get("ExternalAudience").and_then(serde_json::Value::as_bool) == Some(false) {
        p.push(("ExternalAudience".to_owned(), Value::Str("None".to_owned())));
    } else if let Some(k) = known_only {
        p.push(("ExternalAudience".to_owned(), Value::Str(if k { "Known" } else { "All" }.to_owned())));
    }
    for (member, param) in [("StartTime", "StartTime"), ("EndTime", "EndTime")] {
        // `ToEcpExDateTime("yyyy/MM/dd HH:mm:ss")` in the user's zone; a text that does not parse leaves the value alone
        if let Some(n) = text(member).and_then(|t| NaiveDateTime::parse_from_str(t.trim(), FORMAT).ok()) {
            p.push((param.to_owned(), Value::Str(zone.local_to_utc(n).format("%Y-%m-%d %H:%M:%S").to_string())));
        }
    }
    for n in ["InternalMessage", "ExternalMessage"] {
        if let Some(t) = text(n) {
            p.push((n.to_owned(), Value::Str(t)));
        }
    }
    p
}
