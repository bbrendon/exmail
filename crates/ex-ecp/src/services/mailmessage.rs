//! `/ecp/PersonalSettings/MailMessage.svc`: the draft behind the delivery report's `Email This Report`.
//!

use super::{Results, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::Fault;
use ex_directory::shell::Value;

pub const PATH: &str = "/ecp/personalsettings/mailmessage.svc";
const CMDLET: &str = "New-MailMessage";
const ROLE: &str = "Mailbox+New-MailMessage?Subject&Body&BodyFormat@W:Self";

pub async fn call(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    if !method.eq_ignore_ascii_case("NewObject") {
        return Ok(None);
    }
    let args = parse_args("NewObject", body)?;
    if !host.is_in_role(ROLE) {
        return Err(Fault::denied());
    }
    let bad = || Fault::Fault("The request properties aren't valid.".to_owned());
    let Some(properties) = args.get("properties").and_then(serde_json::Value::as_object) else { return Err(bad()) };
    let member = |name: &str| properties.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v).filter(|v| !v.is_null());
    let mut params = Vec::new();
    for name in ["Subject", "Body"] {
        if let Some(v) = member(name) {
            params.push((name.to_owned(), Value::Str(v.as_str().ok_or_else(bad)?.to_owned())));
        }
    }
    // `BodyFormat`: 1 text, 2 HTML, 3 RTF
    let format = match member("BodyFormat") {
        None => "Html".to_owned(),
        Some(v) => match v.as_i64().ok_or_else(bad)? {
            1 => "PlainText".to_owned(),
            2 => "Html".to_owned(),
            3 => "Rtf".to_owned(),
            n => n.to_string(),
        },
    };
    params.push(("BodyFormat".to_owned(), Value::Str(format)));
    let mut r = Results::new("MailMessageRow");
    let Some(objects) = r.run(host, CMDLET, params).await else { return Ok(Some(r.json())) };
    for o in objects {
        let text = |name: &str| o.iter().find(|(k, _)| k == name).map(|(_, v)| v.to_text()).unwrap_or_default();
        let number = match text("BodyFormat").as_str() {
            "Html" => 2,
            "Rtf" => 3,
            _ => 1,
        };
        let identity = V::Id { raw: text("Identity"), display: text("Subject") };
        let members = vec![("Body".to_owned(), V::Str(text("Body"))), ("BodyFormat".to_owned(), V::Int(number)), ("Subject".to_owned(), V::Str(text("Subject")))];
        r.output.push(("MailMessageRow:ECP".to_owned(), identity, members));
    }
    Ok(Some(r.json()))
}
