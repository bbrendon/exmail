//! The Inbox rules of the Exchange Management Shell cmdlets (`Get-InboxRule`, `New-InboxRule`, `Set-InboxRule`,
//! `Remove-InboxRule`, `Enable-InboxRule`, `Disable-InboxRule`): [`ShellInboxRules`] is the [`InboxRules`] the server hands the
//! shell. The members are the `Get-InboxRule` properties, the same ones Outlook on the web's rule commands exchange, so the
//! conversion between the stored rule (`ex-ews` `ops/rules.rs`) and the `InboxRule` object is the one of `options_rules.rs`,
//! not a second one. What the cmdlets add on top is in `ex-directory` (`shell/inboxrule.rs`).

use crate::{actions::Answer, ewsjson::{Dom, parse_xml}, options_rules};
use ex_directory::shell::{BlobState, BoxFut, InboxRules};
use ex_http::AppState;
use ex_store::Account;
use serde_json::{Map, Value, json};

const NS: &str = "xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"";
const OPTIONS: &str = "OWA.UserOptions";
const ENABLED_PONTS: &str = "NewEnabledPonts";
const DELETE_OUTLOOK_DISABLED_RULES: i64 = 0x10;

/// The Inbox rules of every mailbox of the server.
pub struct ShellInboxRules {
    state: AppState,
}

impl ShellInboxRules {
    pub fn new(state: AppState) -> Self {
        Self { state }
    }

    async fn account(&self, id: i64) -> Result<Account, String> {
        self.state.store.account(id).await.map_err(|e| e.to_string())
    }
}

/// The answer of an OWA command as a result: the message of a failure or fault is the error text of the cmdlet.
fn decode(a: Answer) -> Result<Value, String> {
    match a {
        Answer::Json(v) if v["WasSuccessful"] == json!(true) => Ok(v),
        Answer::Json(v) => Err(v["ErrorMessage"].as_str().unwrap_or("The Inbox rule couldn't be saved.").to_owned()),
        Answer::Fault(_, m) => Err(m.to_owned()),
        Answer::FaultOwned(_, m) => Err(m),
        _ => Err("The Inbox rule couldn't be saved.".to_owned()),
    }
}

/// An `Identity` member the OWA commands take: `<mailbox>\<rule id>`.
fn identity(acct: &Account, number: u64) -> Value {
    let raw = format!("{}\\{number}", acct.primary_address);
    json!({"DisplayName": raw, "RawIdentity": raw})
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

async fn ews(state: &AppState, acct: &Account, xml: String) -> Result<Dom, ex_ews::OperationFault> {
    let out = ex_ews::run_operation(state.clone(), acct.clone(), "Exchange2016", xml.as_bytes()).await?;
    parse_xml(&out).map_err(|m| ex_ews::OperationFault { code: "ErrorInternalServerError".into(), message: m })
}

fn find<'a>(d: &'a Dom, name: &str) -> Option<&'a Dom> {
    if d.name == name {
        return Some(d);
    }
    d.children.iter().find_map(|c| find(c, name))
}

/// `<t:Type>` and `<t:Value>` of one side of a dictionary entry.
fn typed(d: &Dom) -> String {
    let ty = d.children.iter().find(|c| c.name == "Type").map(|c| c.text.trim()).unwrap_or("String");
    let values: String = d.children.iter().filter(|c| c.name == "Value").map(|c| format!("<t:Value>{}</t:Value>", esc(&c.text))).collect();
    format!("<t:Type>{ty}</t:Type>{values}")
}

fn name_xml() -> String {
    format!("<t:UserConfigurationName Name=\"{OPTIONS}\"><t:DistinguishedFolderId Id=\"root\"/></t:UserConfigurationName>")
}

/// The dictionary of `OWA.UserOptions` as `(key, value)` XML pairs, `None` when the configuration does not exist.
async fn options(state: &AppState, acct: &Account) -> Result<Option<Vec<(Dom, Dom)>>, String> {
    let req = format!(
        "<m:GetUserConfiguration {NS}><m:UserConfigurationName Name=\"{OPTIONS}\"><t:DistinguishedFolderId Id=\"root\"/></m:UserConfigurationName>\
         <m:UserConfigurationProperties>Dictionary</m:UserConfigurationProperties></m:GetUserConfiguration>"
    );
    let d = match ews(state, acct, req).await {
        Ok(d) => d,
        Err(f) => return Err(f.message),
    };
    match find(&d, "ResponseCode").map(|c| c.text.trim()) {
        Some("NoError") => {}
        Some("ErrorItemNotFound") => return Ok(None),
        other => return Err(format!("The user options of the mailbox couldn't be read ({}).", other.unwrap_or("no answer"))),
    }
    let mut out = Vec::new();
    if let Some(dict) = find(&d, "Dictionary") {
        for e in dict.children.iter().filter(|c| c.name == "DictionaryEntry") {
            let key = e.children.iter().find(|c| c.name == "DictionaryKey");
            let val = e.children.iter().find(|c| c.name == "DictionaryValue");
            if let (Some(k), Some(v)) = (key, val) {
                out.push((k.clone(), v.clone()));
            }
        }
    }
    Ok(Some(out))
}

fn entry_value(entries: &[(Dom, Dom)], key: &str) -> Option<i64> {
    entries
        .iter()
        .find(|(k, _)| k.children.iter().any(|c| c.name == "Value" && c.text == key))
        .and_then(|(_, v)| v.children.iter().find(|c| c.name == "Value"))
        .and_then(|c| c.text.trim().parse().ok())
}

impl InboxRules for ShellInboxRules {
    fn list(&self, account_id: i64, include_hidden: bool) -> BoxFut<'_, Result<Vec<Value>, String>> {
        Box::pin(async move {
            let acct = self.account(account_id).await?;
            let v = decode(options_rules::get_with(&self.state, &acct, include_hidden).await)?;
            Ok(v["InboxRuleCollection"]["InboxRules"].as_array().cloned().unwrap_or_default())
        })
    }

    fn create(&self, account_id: i64, members: Map<String, Value>, remove_blob: bool) -> BoxFut<'_, Result<Value, String>> {
        Box::pin(async move {
            let acct = self.account(account_id).await?;
            let v = decode(options_rules::new_with(&self.state, &acct, &json!({"InboxRule": members}), remove_blob).await)?;
            Ok(v["InboxRule"].clone())
        })
    }

    fn change(&self, account_id: i64, rule_number: u64, mut members: Map<String, Value>, remove_blob: bool) -> BoxFut<'_, Result<(), String>> {
        Box::pin(async move {
            let acct = self.account(account_id).await?;
            members.insert("Identity".into(), identity(&acct, rule_number));
            decode(options_rules::set_with(&self.state, &acct, &json!({"InboxRule": members}), remove_blob).await).map(|_| ())
        })
    }

    fn set_enabled(&self, account_id: i64, rule_number: u64, on: bool, remove_blob: bool) -> BoxFut<'_, Result<bool, String>> {
        Box::pin(async move {
            let found = ex_ews::set_rule_enabled(&self.state.store, account_id, rule_number, on).await.map_err(|e| e.to_string())?;
            if found && remove_blob {
                ex_ews::delete_outlook_blob(&self.state.store, account_id).await.map_err(|e| e.to_string())?;
            }
            Ok(found)
        })
    }

    fn remove(&self, account_id: i64, rule_number: u64, remove_blob: bool) -> BoxFut<'_, Result<(), String>> {
        Box::pin(async move {
            let acct = self.account(account_id).await?;
            decode(options_rules::remove_with(&self.state, &acct, &json!({"Identity": identity(&acct, rule_number)}), remove_blob).await).map(|_| ())
        })
    }

    fn blob(&self, account_id: i64) -> BoxFut<'_, Result<BlobState, String>> {
        Box::pin(async move {
            let acct = self.account(account_id).await?;
            let exists = ex_ews::outlook_blob_exists(&self.state.store, account_id).await.map_err(|e| e.to_string())?;
            let always = match options(&self.state, &acct).await? {
                Some(e) => entry_value(&e, ENABLED_PONTS).is_some_and(|n| n & DELETE_OUTLOOK_DISABLED_RULES != 0),
                None => false,
            };
            Ok(BlobState { exists, always_delete: always })
        })
    }

    fn always_delete_blob(&self, account_id: i64) -> BoxFut<'_, Result<(), String>> {
        Box::pin(async move {
            let acct = self.account(account_id).await?;
            // The bit is or-ed into the integer entry.
            let found = options(&self.state, &acct).await?;
            let exists = found.is_some();
            let mut entries = found.unwrap_or_default();
            let new = entry_value(&entries, ENABLED_PONTS).unwrap_or(0) | DELETE_OUTLOOK_DISABLED_RULES;
            entries.retain(|(k, _)| !k.children.iter().any(|c| c.name == "Value" && c.text == ENABLED_PONTS));
            let mut dict: String = entries.iter().map(|(k, v)| format!("<t:DictionaryEntry><t:DictionaryKey>{}</t:DictionaryKey><t:DictionaryValue>{}</t:DictionaryValue></t:DictionaryEntry>", typed(k), typed(v))).collect();
            dict += &format!(
                "<t:DictionaryEntry><t:DictionaryKey><t:Type>String</t:Type><t:Value>{ENABLED_PONTS}</t:Value></t:DictionaryKey>\
                 <t:DictionaryValue><t:Type>Integer32</t:Type><t:Value>{new}</t:Value></t:DictionaryValue></t:DictionaryEntry>"
            );
            let op = if exists { "UpdateUserConfiguration" } else { "CreateUserConfiguration" };
            let req = format!("<m:{op} {NS}><m:UserConfiguration>{}<t:Dictionary>{dict}</t:Dictionary></m:UserConfiguration></m:{op}>", name_xml());
            let d = ews(&self.state, &acct, req).await.map_err(|f| f.message)?;
            match find(&d, "ResponseCode").map(|c| c.text.trim()) {
                Some("NoError") => Ok(()),
                other => Err(format!("The user options of the mailbox couldn't be saved ({}).", other.unwrap_or("no answer"))),
            }
        })
    }
}
