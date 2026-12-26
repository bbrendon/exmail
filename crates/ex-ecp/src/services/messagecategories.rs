//! `/ecp/RulesEditor/MessageCategories.svc`: the master categories of the logged-on user (the choices of the Inbox rules' `ApplyCategory`
//! phrase, an `EnhancedEnumPicker`).
//!
//! The rows come in the order of the cmdlet (the order of the master list) unless the client sorts them.
//! Trace: `analysis/112-ecp-options-trace.md` section 17.

use super::{Results, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::workflow::Fault;
use crate::fault::js_string;

pub const PATH: &str = "/ecp/ruleseditor/messagecategories.svc";
const GET: &str = "Get-MessageCategory";
const GET_LIST_ROLE: &str = "Get-MessageCategory@R:Self";
/// Bound on the rows of one answer.
const MAX_ROWS: usize = 100_000;

pub async fn call(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    if !method.eq_ignore_ascii_case("GetList") {
        return Ok(None);
    }
    let args = parse_args("GetList", body)?;
    if !host.is_in_role(GET_LIST_ROLE) {
        return Err(Fault::denied());
    }
    // `DataSourceService.GetList`: `sort?.GetSortFunction<L>()` runs before the cmdlet
    let (prop, desc) = match args.get("sort").filter(|s| s.is_object()) {
        Some(s) => (
            s.get("PropertyName").and_then(|v| v.as_str()).unwrap_or("").to_owned(),
            s.get("Direction").and_then(serde_json::Value::as_i64) == Some(1),
        ),
        None => (String::new(), false),
    };
    // the public instance properties of `MessageCategory` (`BindingFlags.IgnoreCase | Instance | Public`): the strings and two
    // that are always null here (`Identity`, `ConfigurationObject`)
    let key: Option<&str> = if prop.is_empty() {
        None
    } else if prop.eq_ignore_ascii_case("DisplayText") || prop.eq_ignore_ascii_case("Value") {
        Some("name")
    } else if prop.eq_ignore_ascii_case("Identity") || prop.eq_ignore_ascii_case("ConfigurationObject") {
        Some("null")
    } else {
        return Err(Fault::Fault("The server can't sort by the requested property.".to_owned()));
    };
    let mut r = Results::new("MessageCategory");
    let Some(objs) = r.run(host, GET, Vec::new()).await else {
        return Ok(Some(r.json()));
    };
    let mut names: Vec<String> = objs
        .iter()
        .take(MAX_ROWS)
        .filter_map(|o| o.iter().find(|(k, _)| k == "Name").map(|(_, v)| v.to_text()))
        .collect();
    // `Enumerable.OrderBy` / `OrderByDescending` are stable; names compare as the current culture does (case-insensitive first)
    if key == Some("name") {
        if desc {
            names.sort_by_key(|n| std::cmp::Reverse(n.to_lowercase()));
        } else {
            names.sort_by_key(|n| n.to_lowercase());
        }
    }
    let rows: Vec<String> = names
        .iter()
        .map(|n| format!("{{\"__type\":\"MessageCategory:ECP\",\"DisplayText\":{0},\"Value\":{0}}}", js_string(n)))
        .collect();
    // the answer of `Results` with its `Output` replaced (the rows have no `Identity`)
    let j = r.json();
    Ok(Some(match j.rfind("\"Output\":[") {
        Some(p) => format!("{}\"Output\":[{}]}}", &j[..p], rows.join(",")),
        None => j,
    }))
}
