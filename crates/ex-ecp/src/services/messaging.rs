//! `/ecp/Customize/EMailSignature.svc`, `MessageFormat.svc`, `MessageOptions.svc`, `ReadReceipts.svc`, `ReadingPane.svc` and
//! `Conversations.svc`: the data of the Messaging page's slabs, all on `Get/Set-MailboxMessageConfiguration` of the executing user.
//!
//! The identity is always the executing user's.

use super::{Results, bad_request, executing_identity, fault_if_null, parse_args};
use crate::ddi::LiveHost;
use crate::ddi::expr::ExprHost;
use crate::ddi::value::V;
use crate::ddi::workflow::{ErrRec, Fault};
use ex_directory::shell::Value;

const GET: &str = "Get-MailboxMessageConfiguration";
const SET: &str = "Set-MailboxMessageConfiguration";
const GET_ROLE: &str = "Get-MailboxMessageConfiguration?Identity@R:Self";
const SET_ROLE: &str = "Get-MailboxMessageConfiguration?Identity@R:Self+Set-MailboxMessageConfiguration?Identity@W:Self";

/// The six services: path, the row type of the contract.
const SERVICES: [(&str, &str); 6] = [
    ("/ecp/customize/emailsignature.svc", "EMailSignatureConfiguration"),
    ("/ecp/customize/messageformat.svc", "MessageFormatConfiguration"),
    ("/ecp/customize/messageoptions.svc", "MessageOptionsConfiguration"),
    ("/ecp/customize/readreceipts.svc", "ReadReceiptsConfiguration"),
    ("/ecp/customize/readingpane.svc", "ReadingPaneConfiguration"),
    ("/ecp/customize/conversations.svc", "ConversationsConfiguration"),
];

pub fn is_path(path: &str) -> bool {
    SERVICES.iter().any(|(p, _)| *p == path)
}

pub async fn call(host: &LiveHost, path: &str, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let Some((_, row)) = SERVICES.iter().find(|(p, _)| *p == path) else { return Ok(None) };
    let Some(m) = ["GetObject", "SetObject"].into_iter().find(|n| n.eq_ignore_ascii_case(method)) else { return Ok(None) };
    let args = parse_args(m, body)?;
    if !host.is_in_role(if m == "GetObject" { GET_ROLE } else { SET_ROLE }) {
        return Err(Fault::denied());
    }
    // `identity = Identity.FromExecutingUserId()`: the identity of the request is never used.
    let id = executing_identity(host).await;
    let ident = host.executing_user().0;
    let mut r = Results::new(row);
    let mut full = true;
    if m == "SetObject" {
        let props = args.get("properties").filter(|p| !p.is_null()).ok_or_else(|| fault_if_null("properties"))?;
        let set = set_parameters(host, row, props)?;
        // `ReturnObjectType`: Full (0, the default) runs the Get again, PartialForList (1) and None (2) do not (these services have no list form)
        full = !matches!(props.get("ReturnObjectType").or_else(|| props.get("returnObjectType")), Some(serde_json::Value::Number(n)) if n.as_i64().is_some_and(|n| n != 0))
            && !matches!(props.get("ReturnObjectType").and_then(|v| v.as_str()), Some(s) if !s.eq_ignore_ascii_case("Full"));
        // the cmdlet runs when the client sent any member (`properties.Any()`, `IgnoreNullOrEmpty = false`)
        if !set.params.is_empty() || !set.errors.is_empty() {
            r.cmdlets.push(SET.to_owned());
            if let Some(e) = set.errors.into_iter().next() {
                r.errors.push(e);
                return Ok(Some(r.json()));
            }
            let mut params = vec![("Identity".to_owned(), Value::Str(ident.clone()))];
            params.extend(set.params);
            r.cmdlets.pop();
            if r.run(host, SET, params).await.is_none() {
                return Ok(Some(r.json()));
            }
        }
    }
    if full
        && let Some(objs) = r.run(host, GET, vec![("Identity".to_owned(), Value::Str(ident))]).await
        && let Some(o) = objs.into_iter().next()
    {
        let members = members(host, row, &o);
        r.output.push((format!("{row}:ECP"), id, members));
    }
    Ok(Some(r.json()))
}

fn field(o: &[(String, V)], n: &str) -> V {
    o.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.clone()).unwrap_or(V::Null)
}

fn text(o: &[(String, V)], n: &str) -> String {
    field(o, n).to_text()
}

fn flag(o: &[(String, V)], n: &str) -> bool {
    matches!(field(o, n), V::Bool(true))
}

fn int(o: &[(String, V)], n: &str) -> i64 {
    match field(o, n) {
        V::Int(i) => i,
        other => other.to_text().trim().parse().unwrap_or(0),
    }
}

/// The value of a flags enumeration the cmdlet shows as text (`Sound, VoiceMailToast`): the bits of its names.
fn flags_value(shown: &str, table: &[(&str, i64)]) -> i64 {
    shown.split(',').map(str::trim).filter_map(|p| table.iter().find(|(n, _)| n.eq_ignore_ascii_case(p)).map(|(_, v)| *v)).fold(0, |m, v| m | v)
}

const NOTIFY: [(&str, i64); 6] = [("None", 0), ("Sound", 1), ("EMailToast", 2), ("VoiceMailToast", 4), ("FaxToast", 8), ("All", 15)];
const FONT_FLAGS: [(&str, i64); 5] = [("Normal", 0), ("Bold", 1), ("Italic", 2), ("Underline", 4), ("All", 7)];

/// The members of the contract of `row`, in the order `DataContractJsonSerializer` writes them (alphabetical).
fn members(host: &LiveHost, row: &str, o: &[(String, V)]) -> Vec<(String, V)> {
    let m = |n: &str, v: V| (n.to_owned(), v);
    let _ = host;
    match row {
        "EMailSignatureConfiguration" => vec![
            m("AutoAddSignature", V::Bool(flag(o, "AutoAddSignature"))),
            m("SignatureHtml", V::Str(super::autoreply::sanitize_html(&text(o, "SignatureHtml")))),
        ],
        "MessageFormatConfiguration" => {
            // `FormatBarState(DefaultFontName, DefaultFontSize, DefaultFontFlags, DefaultFontColor.Remove(0, 1))`
            let flags = flags_value(&text(o, "DefaultFontFlags"), &FONT_FLAGS);
            let color: String = text(o, "DefaultFontColor").chars().skip(1).collect();
            let font = V::Obj(vec![
                ("__type".to_owned(), V::Str("FormatBarState:ECP".to_owned())),
                ("fBold".to_owned(), V::Bool(flags & 1 == 1)),
                ("fItalics".to_owned(), V::Bool(flags & 2 == 2)),
                ("fUnderline".to_owned(), V::Bool(flags & 4 == 4)),
                ("iFontSize".to_owned(), V::Int(int(o, "DefaultFontSize"))),
                ("sFontName".to_owned(), V::Str(text(o, "DefaultFontName"))),
                ("sHighlightColor".to_owned(), V::Null),
                ("sTextColor".to_owned(), V::Str(color)),
            ]);
            vec![
                m("AlwaysShowBcc", V::Bool(flag(o, "AlwaysShowBcc"))),
                m("AlwaysShowFrom", V::Bool(flag(o, "AlwaysShowFrom"))),
                m("DefaultFormat", V::Str(text(o, "DefaultFormat"))),
                m("MessageFont", font),
            ]
        }
        "MessageOptionsConfiguration" => vec![
            m("AfterMoveOrDeleteBehavior", V::Str(text(o, "AfterMoveOrDeleteBehavior"))),
            m("CheckForForgottenAttachments", V::Bool(flag(o, "CheckForForgottenAttachments"))),
            m("EmptyDeletedItemsOnLogoff", V::Bool(flag(o, "EmptyDeletedItemsOnLogoff"))),
            m("NewItemNotification", V::Int(flags_value(&text(o, "NewItemNotification"), &NOTIFY))),
        ],
        "ReadReceiptsConfiguration" => vec![m("ReadReceiptResponse", V::Str(text(o, "ReadReceiptResponse")))],
        "ReadingPaneConfiguration" => vec![
            m("EmailComposeMode", V::Str(text(o, "EmailComposeMode"))),
            m("PreviewMarkAsReadBehavior", V::Str(text(o, "PreviewMarkAsReadBehavior"))),
            m("PreviewMarkAsReadDelaytime", V::Int(int(o, "PreviewMarkAsReadDelaytime"))),
        ],
        // `ShowConversationAsTree` is `bool.ToString().ToLowerInvariant()`
        _ => vec![
            m("ConversationSortOrder", V::Str(text(o, "ConversationSortOrder"))),
            m("HideDeletedItems", V::Bool(flag(o, "HideDeletedItems"))),
            m("ShowConversationAsTree", V::Str(if flag(o, "ShowConversationAsTree") { "true" } else { "false" }.to_owned())),
        ],
    }
}

/// The parameters the members the client sent become, and the errors of conversions PowerShell does before the cmdlet runs.
struct SetParams {
    params: Vec<(String, Value)>,
    errors: Vec<ErrRec>,
}

fn err(message: String, property: &str) -> ErrRec {
    ErrRec { message, property: Some(property.to_owned()), help_url: None, should_continue: None, last_output: None, target: None }
}

/// A member of the request in the JSON the contract's type allows (a wrong type is a deserialization fault).
fn typed<'a>(o: &'a serde_json::Map<String, serde_json::Value>, name: &str) -> Option<&'a serde_json::Value> {
    o.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}

/// `Set<X>Configuration`: only the members the client sent. A string is `$null` (cleared) when null or empty.
fn set_parameters(host: &LiveHost, row: &str, props: &serde_json::Value) -> Result<SetParams, Fault> {
    let mut out = SetParams { params: Vec::new(), errors: Vec::new() };
    let Some(o) = props.as_object() else { return Err(bad_request("SetObject", "The request properties must be an object.")) };
    // `WebServiceParameters.this[name] = value` demands the role of the parameter
    let need = |param: &str| -> Result<(), Fault> {
        if host.is_in_role(&format!("{SET}?{param}@W:Self")) { Ok(()) } else { Err(Fault::denied()) }
    };
    let wrong = |m: &str, t: &str| bad_request("SetObject", &format!("Member '{m}' of the contract expects {t}."));
    let boolean = |out: &mut SetParams, member: &str, param: &str| -> Result<(), Fault> {
        if let Some(v) = typed(o, member) {
            need(param)?;
            // a null is the default of the member (`(bool)(base[...] ?? false)` is only for the getter; the setter takes a bool)
            let b = if v.is_null() { false } else { v.as_bool().ok_or_else(|| wrong(member, "a boolean"))? };
            out.params.push((param.to_owned(), Value::Bool(b)));
        }
        Ok(())
    };
    let string = |out: &mut SetParams, member: &str, param: &str, v: Option<&serde_json::Value>| -> Result<(), Fault> {
        if let Some(v) = v {
            let s = match v {
                serde_json::Value::Null => None,
                serde_json::Value::String(s) => Some(s.clone()),
                _ => return Err(wrong(member, "a string")),
            };
            // a cleared text is `$null` for the cmdlet
            out.params.push((param.to_owned(), s.filter(|s| !s.is_empty()).map_or(Value::Null, Value::Str)));
        }
        Ok(())
    };
    match row {
        "EMailSignatureConfiguration" => {
            if let Some(v) = typed(o, "SignatureHtml") {
                need("SignatureHtml")?;
                // `SetEMailSignatureConfiguration` sends `SignatureHtml` only: `SetMailboxMessageConfiguration.StampChangesOnXsoObject` (the cmdlet)
                // sanitizes it and derives `SignatureText`
                let html = match v {
                    serde_json::Value::Null => String::new(),
                    serde_json::Value::String(s) => s.clone(),
                    _ => return Err(wrong("SignatureHtml", "a string")),
                };
                string(&mut out, "SignatureHtml", "SignatureHtml", Some(&serde_json::Value::String(html)))?;
            }
            boolean(&mut out, "AutoAddSignature", "AutoAddSignature")?;
        }
        "MessageFormatConfiguration" => {
            boolean(&mut out, "AlwaysShowBcc", "AlwaysShowBcc")?;
            boolean(&mut out, "AlwaysShowFrom", "AlwaysShowFrom")?;
            if typed(o, "DefaultFormat").is_some() {
                need("DefaultFormat")?;
                string(&mut out, "DefaultFormat", "DefaultFormat", typed(o, "DefaultFormat"))?;
            }
            if let Some(v) = typed(o, "MessageFont").filter(|v| !v.is_null()) {
                for p in ["DefaultFontName", "DefaultFontSize", "DefaultFontFlags", "DefaultFontColor"] {
                    need(p)?;
                }
                let f = v.as_object().ok_or_else(|| wrong("MessageFont", "an object"))?;
                let get = |n: &str| f.iter().find(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v);
                let flag = |n: &str| get(n).and_then(serde_json::Value::as_bool).unwrap_or(false);
                // `base["DefaultFontName"] = value.sFontName` ... `(FontFlags)(bold | italics << 1 | underline << 2)`, `"#" + sTextColor`
                string(&mut out, "MessageFont", "DefaultFontName", Some(get("sFontName").unwrap_or(&serde_json::Value::Null)))?;
                out.params.push(("DefaultFontSize".to_owned(), Value::Int(get("iFontSize").and_then(serde_json::Value::as_i64).unwrap_or(0))));
                let bits = i64::from(flag("fBold")) | i64::from(flag("fItalics")) << 1 | i64::from(flag("fUnderline")) << 2;
                if let Some(Ok(names)) = ex_directory::shell::flags_names("DefaultFontFlags", bits) {
                    out.params.push(("DefaultFontFlags".to_owned(), Value::List(names)));
                }
                let color = get("sTextColor").and_then(serde_json::Value::as_str).unwrap_or_default();
                out.params.push(("DefaultFontColor".to_owned(), Value::Str(format!("#{color}"))));
            }
        }
        "MessageOptionsConfiguration" => {
            if typed(o, "AfterMoveOrDeleteBehavior").is_some() {
                need("AfterMoveOrDeleteBehavior")?;
                string(&mut out, "AfterMoveOrDeleteBehavior", "AfterMoveOrDeleteBehavior", typed(o, "AfterMoveOrDeleteBehavior"))?;
            }
            if let Some(v) = typed(o, "NewItemNotification") {
                need("NewItemNotification")?;
                let n = v.as_i64().ok_or_else(|| wrong("NewItemNotification", "an integer"))?;
                // an integer is converted to the enumeration by PowerShell before the cmdlet sees it
                match ex_directory::shell::flags_names("NewItemNotification", n) {
                    Some(Ok(names)) => out.params.push(("NewItemNotification".to_owned(), Value::List(names))),
                    Some(Err(e)) => out.errors.push(err(e, "NewItemNotification")),
                    None => {}
                }
            }
            boolean(&mut out, "EmptyDeletedItemsOnLogoff", "EmptyDeletedItemsOnLogoff")?;
            boolean(&mut out, "CheckForForgottenAttachments", "CheckForForgottenAttachments")?;
        }
        "ReadReceiptsConfiguration" => {
            if typed(o, "ReadReceiptResponse").is_some() {
                need("ReadReceiptResponse")?;
                string(&mut out, "ReadReceiptResponse", "ReadReceiptResponse", typed(o, "ReadReceiptResponse"))?;
            }
        }
        "ReadingPaneConfiguration" => {
            if typed(o, "PreviewMarkAsReadBehavior").is_some() {
                need("PreviewMarkAsReadBehavior")?;
                string(&mut out, "PreviewMarkAsReadBehavior", "PreviewMarkAsReadBehavior", typed(o, "PreviewMarkAsReadBehavior"))?;
            }
            if typed(o, "EmailComposeMode").is_some() {
                need("EmailComposeMode")?;
                string(&mut out, "EmailComposeMode", "EmailComposeMode", typed(o, "EmailComposeMode"))?;
            }
            // `OnDeserialized`: the delay is a string; a number from 0 to 30 is the parameter, anything else is a fault when the item is marked
            // as read after a delay (`PreviewMarkAsReadBehavior == Delayed`) and is ignored otherwise
            if let Some(v) = typed(o, "PreviewMarkAsReadDelaytime").filter(|v| !v.is_null()) {
                let s = v.as_str().ok_or_else(|| wrong("PreviewMarkAsReadDelaytime", "a string"))?;
                match s.trim().parse::<i64>() {
                    Ok(n) if (0..=30).contains(&n) => {
                        need("PreviewMarkAsReadDelaytime")?;
                        out.params.push(("PreviewMarkAsReadDelaytime".to_owned(), Value::Int(n)));
                    }
                    _ if typed(o, "PreviewMarkAsReadBehavior").and_then(|b| b.as_str()) == Some("Delayed") => {
                        let msg = host.table_string("OwaOptionStrings", "PreviewMarkAsReadDelaytimeErrorMessage").unwrap_or_default();
                        return Err(Fault::Fault(msg));
                    }
                    _ => {}
                }
            }
        }
        _ => {
            if typed(o, "ConversationSortOrder").is_some() {
                need("ConversationSortOrder")?;
                string(&mut out, "ConversationSortOrder", "ConversationSortOrder", typed(o, "ConversationSortOrder"))?;
            }
            boolean(&mut out, "ShowConversationAsTree", "ShowConversationAsTree")?;
            boolean(&mut out, "HideDeletedItems", "HideDeletedItems")?;
        }
    }
    Ok(out)
}
