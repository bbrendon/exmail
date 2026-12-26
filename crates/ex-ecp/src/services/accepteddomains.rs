//! `/ecp/Organization/AcceptedDomains.svc`: the accepted domains of the drop downs (`AddProxyEmailAddress.aspx`, the pickers of new
//! recipients), a `GetList` over `Get-AcceptedDomain`.
//!

use super::{Results, Row, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::Fault;

pub const PATH: &str = "/ecp/organization/accepteddomains.svc";
const ROLE: &str = "Get-AcceptedDomain@C:OrganizationConfig";

pub async fn call(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let m = method.to_ascii_lowercase();
    if !matches!(m.as_str(), "getlist" | "getmanageddomains" | "getaccepteddomainswithoutexternalrelay") {
        return Ok(None);
    }
    let args = parse_args("GetList", body)?;
    // `PrincipalPermission(Role = "Get-AcceptedDomain@C:OrganizationConfig")`
    if !host.is_in_role(ROLE) {
        return Err(Fault::denied());
    }
    // `GetList`: a missing sort is `Text` ascending
    let (prop, desc) = match args.get("sort").filter(|s| s.is_object()) {
        Some(s) => (s.get("PropertyName").and_then(|v| v.as_str()).unwrap_or("").to_owned(), s.get("Direction").and_then(serde_json::Value::as_i64) == Some(1)),
        None => ("Text".to_owned(), false),
    };
    let mut r = Results::new("AcceptedDomain");
    let Some(objs) = r.run(host, "Get-AcceptedDomain", Vec::new()).await else { return Ok(Some(r.json())) };
    let mut rows: Vec<Row> = Vec::new();
    for o in &objs {
        let f = |n: &str| super::groups::field(o, n).to_text();
        let name = f("DomainName");
        // `!DomainName.IsStar`
        if name == "*" {
            continue;
        }
        let ty = f("DomainType");
        if m == "getaccepteddomainswithoutexternalrelay" && ty.eq_ignore_ascii_case("InternalRelay") {
            continue;
        }
        let selected = matches!(super::groups::field(o, "Default"), V::Bool(true)) || f("Default").eq_ignore_ascii_case("true");
        let fields = vec![("Selected".to_owned(), V::Bool(selected)), ("Text".to_owned(), V::Str(name.clone())), ("Value".to_owned(), V::Str(name.clone()))];
        rows.push(("AcceptedDomain:ECP".to_owned(), V::Id { raw: f("Guid"), display: name }, fields));
    }
    if !prop.is_empty() {
        let key = |row: &Row| -> Option<String> {
            if prop.eq_ignore_ascii_case("Identity") {
                return Some(match &row.1 {
                    V::Id { display, .. } => display.to_lowercase(),
                    _ => String::new(),
                });
            }
            let n = ["Selected", "Text", "Value"].into_iter().find(|n| n.eq_ignore_ascii_case(&prop))?;
            row.2.iter().find(|(k, _)| k == n).map(|(_, v)| v.to_text().to_lowercase())
        };
        if !["Selected", "Text", "Value", "Identity"].iter().any(|n| n.eq_ignore_ascii_case(&prop)) {
            return Err(Fault::Fault("The server can't sort by the requested property.".to_owned()));
        }
        if desc {
            rows.sort_by_key(|row| std::cmp::Reverse(key(row)));
        } else {
            rows.sort_by_key(key);
        }
    }
    r.output = rows;
    Ok(Some(r.json()))
}
