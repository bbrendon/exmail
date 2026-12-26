//! The helper classes DDI files name in `Service.LambdaExpressionHelper` and call from expressions:
//! `StringExtension` (the pickers' search text to a recipient filter), `Office365GroupHelper`, `DistributionGroupHelper`.
//! The filters are OPath strings
//! (`GenerateInfixString`): the cmdlet parses them, so only their meaning matters.

use super::expr::{ExprError, ExprHost};
use super::value::V;

fn err<T>(m: impl Into<String>) -> Result<T, ExprError> {
    Err(ExprError::Eval(m.into()))
}

/// `-like 'text*'` of an OPath filter (`TextFilter` with `MatchOptions.Prefix`); quotes are doubled.
fn prefix(prop: &str, text: &str) -> String {
    format!("{prop} -like '{}*'", text.replace('\'', "''"))
}

fn or_of(parts: Vec<String>) -> String {
    parts.into_iter().map(|p| format!("({p})")).collect::<Vec<_>>().join(" -or ")
}

/// `StringExtension.ANRToQueryFilter`: name, display name, alias, first name, last name.
fn anr_filter(text: &str) -> String {
    or_of(["Name", "DisplayName", "Alias", "FirstName", "LastName"].iter().map(|p| prefix(p, text)).collect())
}

/// An argument that is `DBNull` (or null) is the empty text.
fn text_or_empty(v: &V) -> String {
    match v {
        V::Null => String::new(),
        v => v.to_text(),
    }
}

/// `StringExtension.ANRToRecipientFilterString(anr, additionalFilter)`.
pub fn anr_to_recipient_filter_string(anr: &V, additional: &V) -> Result<V, ExprError> {
    let text = text_or_empty(anr);
    let extra = if matches!(additional, V::Null) { "RecipientTypeDetails -eq 'User,DisabledUser'".to_owned() } else { additional.to_text() };
    let anr = if text.is_empty() { String::new() } else { anr_filter(&text) };
    match (anr.is_empty(), extra.is_empty()) {
        (false, false) => Ok(V::Str(format!("({anr}) -and ({extra})"))),
        (false, true) => Ok(V::Str(anr)),
        (true, false) => Ok(V::Str(extra)),
        // The original throws ArgumentOutOfRange: an empty -Filter would fail in the cmdlet.
        (true, true) => err("Return null or empty filter will cause DDI service fail because -Filter:\"\" will fail in cmdlet."),
    }
}

/// `StringExtension.FFOANRToRecipientFilterString`.
pub fn ffo_anr_to_recipient_filter_string(anr: &V) -> V {
    let text = text_or_empty(anr);
    if text.is_empty() {
        return V::Str(String::new());
    }
    V::Str(or_of(["DisplayName", "Alias", "FirstName", "LastName", "EmailAddresses"].iter().map(|p| prefix(p, &text)).collect()))
}

/// `StringExtension.ToGroupFilterString`.
pub fn to_group_filter_string(search: &V, additional: &V) -> V {
    let text = text_or_empty(search);
    let text = text.trim();
    let extra = additional.to_text();
    if text.is_empty() {
        return V::Str(extra);
    }
    V::Str(format!("({}) -and {extra}", or_of(vec![prefix("DisplayName", text), prefix("Name", text)])))
}

/// `StringExtension.ToPropertiesString(propertyList, customProperties, defaultValue)`.
pub fn to_properties_string(list: &V, custom: &V, default: &V) -> V {
    let (l, c) = (text_or_empty(list), text_or_empty(custom));
    if !l.is_empty() {
        return V::Str(l);
    }
    if !c.is_empty() {
        return V::Str(format!("{c},{}", default.to_text()));
    }
    V::Str(default.to_text())
}

/// `StringExtension.ToArrayOfStrings` (`StringArrayConverter`: comma separated, blanks trimmed, empty items dropped).
pub fn to_array_of_strings(v: &V) -> V {
    match v {
        V::Null => V::Null,
        v => V::List(v.to_text().split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| V::Str(s.to_owned())).collect()),
    }
}

/// The property names `StringExtension.QueryNameToPropertyDef` knows (the picker's column filters), with the boolean ones.
const QUERY_PROPERTIES: &[&str] = &[
    "DisplayName", "Alias", "Department", "EmailAddresses", "ExternalEmailAddress", "FirstName", "LastName", "RecipientTypeDetails", "City", "Company",
    "CountryOrRegion", "CustomAttribute1", "CustomAttribute2", "CustomAttribute3", "CustomAttribute4", "CustomAttribute5", "CustomAttribute6",
    "CustomAttribute7", "CustomAttribute8", "CustomAttribute9", "CustomAttribute10", "CustomAttribute11", "CustomAttribute12", "CustomAttribute13",
    "CustomAttribute14", "CustomAttribute15", "Database", "EmailAddressPolicyEnabled", "LitigationHoldEnabled", "ManagedBy", "Manager",
    "MemberOfGroup", "Office", "Location", "ServerName", "StateOrProvince", "Title", "UMEnabled", "UMMailboxPolicy",
];
const BOOL_PROPERTIES: &[&str] = &["EmailAddressPolicyEnabled", "LitigationHoldEnabled", "UMEnabled"];

/// `StringExtension.ToRecipeintFilterString(serialized, additionalFilter)`: the picker's `[[name, operator, value], ...]` JSON.
pub fn to_recipient_filter_string(serialized: &V, additional: &str) -> Result<V, ExprError> {
    let text = match serialized {
        V::Null => String::new(),
        v => v.to_text(),
    };
    let mut parts: Vec<String> = Vec::new();
    if !text.is_empty() {
        let items: serde_json::Value = serde_json::from_str(&text).map_err(|e| ExprError::Eval(format!("invalid JSON primitive: {e}")))?;
        let Some(items) = items.as_array() else { return err("the filter is not an array") };
        for item in items {
            let Some(row) = item.as_array().filter(|r| r.len() >= 3) else { return err("the filter item is not a [name, operator, value] array") };
            let name = row[0].as_str().unwrap_or_default();
            if name.eq_ignore_ascii_case("ANR") {
                for t in row[2].as_array().into_iter().flatten().filter_map(|t| t.as_str()).filter(|t| !t.is_empty()) {
                    // The recipient types whose name starts with the text, then the text filters (`ToRecipeintFilterString`).
                    let mut o: Vec<String> = super::helpers::RECIPIENT_TYPE_DETAILS
                        .iter()
                        .filter(|n| n.len() >= t.len() && n[..t.len()].eq_ignore_ascii_case(t))
                        .map(|n| format!("RecipientTypeDetails -eq '{n}'"))
                        .collect();
                    o.extend(["DisplayName", "Alias", "FirstName", "LastName", "Department"].iter().map(|p| prefix(p, t)));
                    o.push(format!("EmailAddresses -eq '{}'", t.replace('\'', "''")));
                    parts.push(or_of(o));
                }
                continue;
            }
            let Some(prop) = QUERY_PROPERTIES.iter().find(|p| p.eq_ignore_ascii_case(name)) else { return err(format!("The given key '{name}' was not present in the dictionary.")) };
            let op = row[1].as_str().unwrap_or_default().to_ascii_lowercase();
            let val = row[2].as_str().map_or_else(|| row[2].to_string(), str::to_owned);
            match op.as_str() {
                "equals" if BOOL_PROPERTIES.contains(prop) && !val.eq_ignore_ascii_case("true") => parts.push(format!("-not ({prop} -eq $true)")),
                "equals" if BOOL_PROPERTIES.contains(prop) => parts.push(format!("{prop} -eq $true")),
                "equals" => parts.push(format!("{prop} -eq '{}'", val.replace('\'', "''"))),
                "startswith" => parts.push(prefix(prop, &val)),
                other => return err(format!("Operator {other} is not reconized.")),
            }
        }
    }
    if parts.is_empty() {
        return Ok(V::Str(additional.to_owned()));
    }
    Ok(V::Str(format!("({}) -and {additional}", parts.iter().map(|p| format!("({p})")).collect::<Vec<_>>().join(" -and "))))
}

/// `RecipientTypeDetails` names (`Microsoft.Exchange.Data.Directory.Recipient.RecipientTypeDetails`) the search text can match.
pub const RECIPIENT_TYPE_DETAILS: &[&str] = &[
    "UserMailbox", "LinkedMailbox", "SharedMailbox", "LegacyMailbox", "RoomMailbox", "EquipmentMailbox", "MailContact", "MailUser", "MailUniversalDistributionGroup",
    "MailNonUniversalGroup", "MailUniversalSecurityGroup", "DynamicDistributionGroup", "PublicFolder", "SystemAttendantMailbox", "SystemMailbox", "MailForestContact",
    "User", "Contact", "UniversalDistributionGroup", "UniversalSecurityGroup", "NonUniversalGroup", "DisabledUser", "MicrosoftExchange", "ArbitrationMailbox",
    "MailboxPlan", "LinkedUser", "RoomList", "DiscoveryMailbox", "RoleGroup", "RemoteUserMailbox", "RemoteRoomMailbox", "RemoteEquipmentMailbox",
    "RemoteSharedMailbox", "PublicFolderMailbox", "TeamMailbox", "RemoteTeamMailbox", "MonitoringMailbox", "GroupMailbox", "LinkedRoomMailbox",
    "AuditLogMailbox", "RemoteGroupMailbox", "SchedulingMailbox", "GuestMailUser", "AuxAuditLogMailbox", "SupervisoryReviewPolicyMailbox",
];

/// `Office365GroupHelper.GenerateRecipientTypeDetailsText`: the display text of a recipient type; any other keeps its name.
pub fn generate_recipient_type_details_text(v: &V, host: &dyn ExprHost) -> V {
    let name = match v {
        V::Null => return V::Str(String::new()),
        v => v.to_text(),
    };
    let key = match name.as_str() {
        "UserMailbox" => "UserMailboxRecipientTypeText",
        "MailContact" => "MailContactRecipientTypeText",
        "MailUser" => "MailUserRecipientTypeText",
        "MailUniversalDistributionGroup" | "MailNonUniversalGroup" => "DistributionGroupText",
        "MailUniversalSecurityGroup" => "SecurityGroupText",
        "DynamicDistributionGroup" => "DynamicDistributionGroupText",
        "GroupMailbox" => "Office365GroupText",
        _ => return V::Str(name),
    };
    V::Str(host.string(key).unwrap_or(name))
}

/// `DistributionGroupHelper.GenerateGroupTypeText`: only the group types; any other value is an `InvalidOperationException`.
pub fn generate_group_type_text(v: &V, host: &dyn ExprHost) -> Result<V, ExprError> {
    let name = match v {
        V::Null => return Ok(V::Str(String::new())),
        v => v.to_text(),
    };
    let key = match name.as_str() {
        "MailUniversalDistributionGroup" | "MailNonUniversalGroup" => "DistributionGroupText",
        "MailUniversalSecurityGroup" => "SecurityGroupText",
        "DynamicDistributionGroup" => "DynamicDistributionGroupText",
        "GroupMailbox" => "Office365GroupText",
        _ => return err("Operation is not valid due to the current state of the object."),
    };
    Ok(V::Str(host.string(key).unwrap_or(name)))
}

/// `Office365GroupHelper.GetSupportedRecipientTypeDetailsForSenderRestrictionsArray`.
pub fn supported_recipient_types_for_sender_restrictions() -> V {
    to_array_of_strings(&V::Str("UserMailbox,MailUser,MailContact,MailNonUniversalGroup,MailUniversalDistributionGroup,MailUniversalSecurityGroup,DynamicDistributionGroup,GroupMailbox".into()))
}

/// `MailboxPropertiesHelper.UnlimitedByteQuantifiedSizeToString`: the byte count of a size (`1 GB (1,073,741,824 bytes)` or a bare
/// number), `unlimited` for an unlimited one, empty for anything else.
pub fn unlimited_size_to_bytes_string(v: &V) -> String {
    let t = v.to_text();
    let t = t.trim();
    if t.eq_ignore_ascii_case("unlimited") {
        return "unlimited".into();
    }
    if let Some(i) = t.find('(') {
        let digits: String = t[i + 1..].chars().take_while(|c| *c != ' ' && *c != ')').filter(char::is_ascii_digit).collect();
        if !digits.is_empty() {
            return digits;
        }
    }
    if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) {
        return t.to_owned();
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(t: &str) -> V {
        V::Str(t.to_owned())
    }

    #[test]
    fn anr_filters() {
        let f = anr_to_recipient_filter_string(&s("O'Neil"), &V::Null).unwrap().to_text();
        assert_eq!(f, "((Name -like 'O''Neil*') -or (DisplayName -like 'O''Neil*') -or (Alias -like 'O''Neil*') -or (FirstName -like 'O''Neil*') -or (LastName -like 'O''Neil*')) -and (RecipientTypeDetails -eq 'User,DisabledUser')");
        assert_eq!(anr_to_recipient_filter_string(&V::Null, &s("RecipientTypeDetails -eq 'MailUser'")).unwrap().to_text(), "RecipientTypeDetails -eq 'MailUser'");
        assert!(anr_to_recipient_filter_string(&V::Null, &s("")).is_err());
        assert_eq!(to_group_filter_string(&V::Null, &s("x")).to_text(), "x");
        assert_eq!(to_group_filter_string(&s(" ab "), &s("x -eq 1")).to_text(), "((DisplayName -like 'ab*') -or (Name -like 'ab*')) -and x -eq 1");
        assert_eq!(to_properties_string(&V::Null, &s("A"), &s("B")).to_text(), "A,B");
        assert_eq!(to_properties_string(&s("L"), &s("A"), &s("B")).to_text(), "L");
        assert_eq!(to_array_of_strings(&s("a, b,,c")), V::List(vec![s("a"), s("b"), s("c")]));
    }

    #[test]
    fn picker_filter_json() {
        let f = to_recipient_filter_string(&s(r#"[["Department","startswith","Sa"],["UMEnabled","equals","false"]]"#), "RecipientTypeDetails -eq 'MailUser'").unwrap().to_text();
        assert_eq!(f, "((Department -like 'Sa*') -and (-not (UMEnabled -eq $true))) -and RecipientTypeDetails -eq 'MailUser'");
        let f = to_recipient_filter_string(&s(r#"[["ANR","contains",["Mail"]]]"#), "X").unwrap().to_text();
        assert!(f.contains("RecipientTypeDetails -eq 'MailContact'") && f.contains("DisplayName -like 'Mail*'") && f.ends_with("-and X"), "{f}");
        assert_eq!(to_recipient_filter_string(&V::Null, "X").unwrap().to_text(), "X");
        assert!(to_recipient_filter_string(&s(r#"[["Department","contains","x"]]"#), "X").is_err(), "an operator the original does not know");
        assert!(to_recipient_filter_string(&s(r#"[["NoSuch","equals","x"]]"#), "X").is_err());
        assert!(to_recipient_filter_string(&s("not json"), "X").is_err());
    }
}

