//! `/ecp/Pickers/SecurityPrincipalPicker.svc`: the members a role group can take (`UsersGroups/{New,Edit,Copy}AdminRoleGroup.aspx`).
//!

use super::{Results, Row, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::{ErrRec, Fault};
use ex_directory::shell::Value;

pub const PATH: &str = "/ecp/pickers/securityprincipalpicker.svc";
const GET_LIST_ROLE: &str = "Get-SecurityPrincipal?ResultSize&Filter&Types&RoleGroupAssignable";
const SORTABLE: [&str; 6] = ["DisplayName", "InFolder", "Name", "SpriteId", "IconAltText", "Identity"];

/// `SearchTextFilter.TranslateBasicFilter`: `StartsWith` on the filterable properties, `'` doubled, trailing `*` dropped.
fn search(text: &str) -> Option<String> {
    let t = text.replace('\'', "''");
    let t = t.trim_end_matches('*');
    (!t.is_empty()).then(|| format!("Name -like '{t}*' -or DisplayName -like '{t}*'"))
}

pub async fn call(host: &LiveHost, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    if !method.eq_ignore_ascii_case("GetList") {
        return Ok(None);
    }
    let args = parse_args("GetList", body)?;
    if !host.is_in_role(GET_LIST_ROLE) {
        return Err(Fault::denied());
    }
    let filter = args.get("filter").and_then(|v| v.as_object());
    let member = |n: &str| filter.and_then(|o| o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n))).map(|(_, v)| v);
    let mut r = Results::new("SecurityPrincipalPickerObject");
    // `ResultSizeFilter`: 500 unless the client sends `ResultSize`
    let size = member("ResultSize").and_then(serde_json::Value::as_i64).unwrap_or(500);
    if !(0..=i64::from(u32::MAX)).contains(&size) {
        r.cmdlets.push("Get-SecurityPrincipal".to_owned());
        r.errors.push(ErrRec {
            message: format!("Cannot convert value \"{size}\" to type \"System.UInt32\". Error: \"Value was either too large or too small for a UInt32.\""),
            property: Some("ResultSize".to_owned()),
            ..Default::default()
        });
        return Ok(Some(r.json()));
    }
    let mut params = vec![
        ("ResultSize".to_owned(), Value::Int(size)),
        ("Types".to_owned(), Value::List(vec!["UniversalSecurityGroup".to_owned(), "User".to_owned()])),
        ("RoleGroupAssignable".to_owned(), Value::Bool(true)),
    ];
    if let Some(f) = member("SearchText").and_then(|v| v.as_str()).and_then(search) {
        params.push(("Filter".to_owned(), Value::Str(f)));
    }
    let objs = r.run(host, "Get-SecurityPrincipal", params).await;
    // `Strings.WarningMoreResultsAvailable` is shown as `ClientStrings.ListViewMoreResultsWarning`
    for w in &mut r.warnings {
        if w.starts_with("There are more results available than are currently displayed.") {
            *w = "There are more results available than are currently displayed.".to_owned();
        }
    }
    let Some(objs) = objs else { return Ok(Some(r.json())) };
    let mut rows: Vec<Row> = objs
        .iter()
        .map(|o| {
            let f = |n: &str| super::groups::field(o, n).to_text();
            // `SecurityPrincipalType`: 1 (user) the mailbox sprite, 2 (group) the distribution group sprite
            let (sprite, alt) = if f("Type") == "User" { ("CommandSprite BE-CS", "MailboxAltText") } else { ("CommandSprite AA-CS", "DistributionGroupAltText") };
            let id = V::Id { raw: f("Guid"), display: f("Name") };
            let m = vec![
                ("DisplayName".to_owned(), V::Str(f("DisplayName"))),
                ("IconAltText".to_owned(), V::Str(ExprHost::string(host, alt).unwrap_or_default())),
                ("InFolder".to_owned(), V::Str(f("InFolder"))),
                ("Name".to_owned(), V::Str(f("Name"))),
                ("SpriteId".to_owned(), V::Str(sprite.to_owned())),
            ];
            ("SecurityPrincipalPickerObject:ECP".to_owned(), id, m)
        })
        .collect();
    // `DataSourceService.GetList(.., "Name")`, `SortOptions.GetSortFunction`
    let sort = args.get("sort").and_then(|v| v.as_object());
    let (prop, desc) = match sort {
        Some(s) => (s.get("PropertyName").and_then(|v| v.as_str()).unwrap_or(""), s.get("Direction").and_then(serde_json::Value::as_i64) == Some(1)),
        None => ("Name", false),
    };
    if !prop.is_empty() {
        let Some(p) = SORTABLE.iter().find(|n| n.eq_ignore_ascii_case(prop)) else { return Err(Fault::Fault("The server can't sort by the requested property.".to_owned())) };
        let key = |row: &Row| match &row.1 {
            V::Id { display, .. } if *p == "Identity" => display.to_lowercase(),
            _ => row.2.iter().find(|(k, _)| k == p).map(|(_, v)| v.to_text().to_lowercase()).unwrap_or_default(),
        };
        if desc {
            rows.sort_by_key(|row| std::cmp::Reverse(key(row)));
        } else {
            rows.sort_by_key(key);
        }
    }
    r.output = rows;
    Ok(Some(r.json()))
}
