//! The hand-written web services of `PhoneVoice/ActiveSyncAccess.aspx`: `ActiveSyncSettings.svc`, `DeviceAccessRules.svc`,
//! `QuarantinedDevices.svc` and the rule dialog's `Pickers/DeviceClassPicker.svc` (`analysis/122-ecp-device-classes-trace.md`). Every call runs the cmdlets the original runs, as the caller. Trace: `analysis/111-ecp-mobile-trace.md`.
//!
//! The `[PrincipalPermission]` strings
//! are checked first; a failure is the access-denied fault.

use crate::ddi::workflow::Fault;
use crate::dss::{Args, Ctx, Obj, Results, word_cmp, arr, b, envelope, id_array, ident, list, null_fault, obj, s, text};
use ex_directory::shell::Value;

pub const SERVICES: &[&str] = &["phonevoice/activesyncsettings.svc", "phonevoice/deviceaccessrules.svc", "phonevoice/quarantineddevices.svc", "pickers/deviceclasspicker.svc"];

/// `/ecp/<dir>/<svc>.svc/<method>` of one of the services above: `(service, method)`.
pub fn route(lpath: &str) -> Option<(&'static str, &str)> {
    let rest = lpath.strip_prefix("/ecp/")?;
    let i = rest.find(".svc/")?;
    let svc = &rest[..i + 4];
    let method = &rest[i + 5..];
    SERVICES.iter().find(|s| s.eq_ignore_ascii_case(svc)).map(|s| (*s, method))
}

const SETTINGS_GET: &str = "Get-ActiveSyncOrganizationSettings?Identity@C:OrganizationConfig";
const SETTINGS_SET: &str = "Get-ActiveSyncOrganizationSettings?Identity@C:OrganizationConfig+Set-ActiveSyncOrganizationSettings?Identity@C:OrganizationConfig";
const RULE_LIST: &str = "Get-ActiveSyncDeviceAccessRule@C:OrganizationConfig";
const RULE_GET: &str = "Get-ActiveSyncDeviceAccessRule?Identity@C:OrganizationConfig";
const RULE_NEW_DATA: &str = "Get-MobileDevice?Identity@R:Organization";
const RULE_NEW: &str = "New-ActiveSyncDeviceAccessRule@C:OrganizationConfig";
const RULE_REMOVE: &str = "Remove-ActiveSyncDeviceAccessRule?Identity@C:OrganizationConfig";
const RULE_SET: &str = "Get-ActiveSyncDeviceAccessRule?Identity@C:OrganizationConfig+Set-ActiveSyncDeviceAccessRule?Identity@C:OrganizationConfig";
const DEVICE_LIST: &str = "Get-MobileDevice?ResultSize&Filter&ActiveSync&RestApi@R:Organization";
const DEVICE_ALLOW: &str = "Get-MobileDevice?Identity@R:Organization+Get-CASMailbox?Identity@R:Organization+Set-CASMailbox?Identity&ActiveSyncAllowedDeviceIDs@W:Organization";
const DEVICE_BLOCK: &str = "Get-MobileDevice?Identity@R:Organization+Get-CASMailbox?Identity@R:Organization+Set-CASMailbox?Identity&ActiveSyncBlockedDeviceIDs@W:Organization";

/// Runs one call; `Ok(None)` is a method the service does not have.
pub async fn call(c: &Ctx<'_>, svc: &str, method: &str, body: &[u8]) -> Result<Option<String>, Fault> {
    let args = if body.iter().all(u8::is_ascii_whitespace) {
        serde_json::Value::Object(Default::default())
    } else {
        serde_json::from_slice(body).map_err(|e| Fault::Exception { ty: "System.Runtime.Serialization.SerializationException", message: e.to_string(), cause: None })?
    };
    let serde_json::Value::Object(args) = args else { return Err(Fault::Fault("The request body must be an object.".into())) };
    let a = Args(args);
    let j = match (svc, method.to_ascii_lowercase().as_str()) {
        ("phonevoice/activesyncsettings.svc", "getobject") => settings_get(c).await?,
        ("phonevoice/activesyncsettings.svc", "setobject") => settings_set(c, &a).await?,
        ("phonevoice/deviceaccessrules.svc", "getlist") => rules_list(c, &a).await?,
        ("phonevoice/deviceaccessrules.svc", "getobject") => rule_get(c, &a, false).await?,
        ("phonevoice/deviceaccessrules.svc", "getobjectforlist") => rule_get(c, &a, true).await?,
        ("phonevoice/deviceaccessrules.svc", "getobjectfornew") => rule_data(c, &a).await?,
        ("phonevoice/deviceaccessrules.svc", "newobject") => rule_new(c, &a).await?,
        ("phonevoice/deviceaccessrules.svc", "setobject") => rule_set(c, &a).await?,
        ("phonevoice/deviceaccessrules.svc", "removeobjects") => rule_remove(c, &a).await?,
        ("phonevoice/quarantineddevices.svc", "getlist") => quarantined_list(c).await?,
        ("phonevoice/quarantineddevices.svc", "allowdevice") => device_list_edit(c, &a, true).await?,
        ("phonevoice/quarantineddevices.svc", "blockdevice") => device_list_edit(c, &a, false).await?,
        ("pickers/deviceclasspicker.svc", "getlist") => device_classes(c, &a).await?,
        _ => return Ok(None),
    };
    Ok(Some(j))
}

fn str_of(j: &serde_json::Value, n: &str) -> Option<String> {
    j.get(n).and_then(serde_json::Value::as_str).map(str::to_owned)
}

/// `PowerShellResults` without `Output`.
pub(crate) fn base_envelope(r: &Results) -> String {
    let mut j = envelope("PowerShellResults:ECP", r, &[]);
    j.truncate(j.len() - ",\"Output\":[]}".len());
    j.push('}');
    j
}

// ---- ActiveSyncSettings.svc

async fn settings_object(c: &Ctx<'_>, r: &mut Results) -> Option<String> {
    let o = c.run(r, "Get-ActiveSyncOrganizationSettings", vec![]).await?.into_iter().next()?;
    let text_of = |n: &str| text(&o, n);
    // `RecipientObjectResolver.ResolveSmtpAddress`: the recipients that resolve, one row each
    let mut rows = Vec::new();
    let mut quiet = Results::default();
    for a in list(&o, "AdminMailRecipients") {
        let Some(rcpt) = c.run(&mut quiet, "Get-Recipient", vec![("Identity", Value::Str(a))]).await.and_then(|v| v.into_iter().next()) else { continue };
        rows.push(recipient_row(c, &rcpt));
    }
    let level = text_of("DefaultAccessLevel");
    let desc_key = match level.as_str() {
        "Allow" => "AccessLevelDescriptionAllow",
        "Block" => "AccessLevelDescriptionBlock",
        _ => "AccessLevelDescriptionQuarantine",
    };
    let insert = text_of("UserMailInsert");
    let any = !rows.is_empty();
    Some(obj(
        "ActiveSyncSettings:ECP",
        vec![
            ("Identity", ident(&text_of("Guid"), &text_of("Name"))),
            ("AdminMailRecipients", arr(rows)),
            ("AdminMailRecipientsDescription", s(&(c.string)(if any { "QNoteEmailsDescriptionYes" } else { "QNoteEmailsDescriptionNo" }).unwrap_or_default())),
            ("Caption", s(&(c.string)("EditActiveSyncSettingsCaption").unwrap_or_default())),
            ("DefaultAccessLevel", s(&level)),
            ("DefaultAccessLevelDescription", s(&(c.string)(desc_key).unwrap_or_default())),
            ("UserMailInsert", s(&insert)),
            ("UserMailInsertDescription", s(&(c.string)(if insert.is_empty() { "EmailInsertDescriptionNo" } else { "EmailInsertDescriptionYes" }).unwrap_or_default())),
        ],
    ))
}

/// `RecipientObjectResolverRow`.
fn recipient_row(c: &Ctx<'_>, o: &Obj) -> String {
    let name = text(o, "Name");
    let display = Some(text(o, "DisplayName")).filter(|d| !d.is_empty()).unwrap_or_else(|| name.clone());
    let rtd = text(o, "RecipientTypeDetails");
    let (sprite, alt) = match rtd.as_str() {
        "UserMailbox" => ("BE-CS", "MailboxAltText"),
        "SharedMailbox" => ("BE-CS", "SharedAltText"),
        "RoomMailbox" => ("BE-CS", "RoomAltText"),
        "EquipmentMailbox" => ("BE-CS", "EquipmentAltText"),
        t if t.contains("Group") => ("AA-CS", "DistributionGroupAltText"),
        _ => ("BE-CS", "MailboxAltText"),
    };
    obj(
        "RecipientObjectResolverRow:ECP",
        vec![
            ("Identity", ident(&text(o, "Guid"), &name)),
            ("DisplayName", s(&display)),
            ("IconAltText", s(&(c.string)(alt).unwrap_or_default())),
            ("PrimarySmtpAddress", s(&text(o, "PrimarySmtpAddress"))),
            ("RecipientTypeDetailsString", s(&rtd)),
            ("SpriteId", s(&format!("CommandSprite {sprite}"))),
        ],
    )
}

async fn settings_get(c: &Ctx<'_>) -> Result<String, Fault> {
    c.allowed(SETTINGS_GET)?;
    let mut r = Results::default();
    let out: Vec<String> = settings_object(c, &mut r).await.into_iter().collect();
    Ok(envelope("ActiveSyncSettingsResults:ECP", &r, &out))
}

async fn settings_set(c: &Ctx<'_>, a: &Args) -> Result<String, Fault> {
    c.allowed(SETTINGS_SET)?;
    let Some(props) = a.get("properties").and_then(serde_json::Value::as_object) else { return Err(null_fault("properties")) };
    let mut params: Vec<(&str, Value)> = Vec::new();
    for (k, v) in props {
        let name = match k.to_ascii_lowercase().as_str() {
            "defaultaccesslevel" => "DefaultAccessLevel",
            "adminmailrecipients" => "AdminMailRecipients",
            "usermailinsert" => "UserMailInsert",
            _ => continue,
        };
        params.push((
            name,
            match v {
                serde_json::Value::Null => Value::Null,
                serde_json::Value::Array(l) => Value::List(l.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect()),
                x => Value::Str(x.as_str().unwrap_or_default().to_owned()),
            },
        ));
    }
    let mut r = Results::default();
    let ok = c.run(&mut r, "Set-ActiveSyncOrganizationSettings", params).await.is_some();
    let mut out = Vec::new();
    if ok {
        out.extend(settings_object(c, &mut r).await);
    }
    Ok(envelope("ActiveSyncSettingsResults:ECP", &r, &out))
}

// ---- DeviceAccessRules.svc

fn characteristic_text(c: &Ctx<'_>, ch: &str) -> Result<String, Fault> {
    let key = match ch {
        "DeviceType" => "DeviceAccessRulesDeviceType",
        "DeviceModel" => "DeviceAccessRulesDeviceModel",
        "DeviceOS" => "DeviceAccessRulesDeviceOS",
        "UserAgent" => "DeviceAccessRulesUserAgent",
        _ => return Err(Fault::Fault((c.string)("InvalidDeviceAccessCharacteristic").unwrap_or_default())),
    };
    Ok((c.string)(key).unwrap_or_default())
}

fn level_text(c: &Ctx<'_>, level: &str) -> Result<String, Fault> {
    let key = match level {
        "Allow" => "DeviceAccessRulesAllow",
        "Block" => "DeviceAccessRulesBlock",
        "Quarantine" => "DeviceAccessRulesQuarantine",
        _ => return Err(Fault::Fault((c.string)("InvalidAccessLevel").unwrap_or_default())),
    };
    Ok((c.string)(key).unwrap_or_default())
}

/// `DeviceAccessRuleRow` members in the serializer's order: `Identity`, then the rest alphabetical.
fn rule_members(c: &Ctx<'_>, o: &Obj) -> Result<Vec<(&'static str, String)>, Fault> {
    let name = text(o, "Name");
    Ok(vec![
        ("Identity", ident(&text(o, "Guid"), &name)),
        ("AccessLevelDescription", s(&level_text(c, &text(o, "AccessLevel"))?)),
        ("CharacteristicDescription", s(&characteristic_text(c, &text(o, "Characteristic"))?)),
        ("Name", s(&name)),
        ("QueryString", s(&text(o, "QueryString"))),
    ])
}

fn query_string(is_wildcard: bool, q: &str) -> String {
    obj("DeviceAccessRuleQueryString:ECP", vec![("IsWildcard", b(is_wildcard)), ("QueryString", s(q))])
}

fn rule_row(c: &Ctx<'_>, o: &Obj) -> Result<String, Fault> {
    Ok(obj("DeviceAccessRuleRow:ECP", rule_members(c, o)?))
}

/// `DeviceAccessRule`: the row plus `AccessLevel` and the two query strings.
fn rule_full(c: &Ctx<'_>, o: &Obj) -> Result<String, Fault> {
    let (all_models, all_types) = ((c.string)("DeviceModelPickerAll").unwrap_or_default(), (c.string)("DeviceTypePickerAll").unwrap_or_default());
    let q = text(o, "QueryString");
    let (ty, model) = match text(o, "Characteristic").as_str() {
        "DeviceType" => (query_string(false, &q), query_string(true, &all_models)),
        "DeviceModel" => (query_string(true, &all_types), query_string(false, &q)),
        "DeviceOS" | "UserAgent" => (query_string(true, &all_types), query_string(true, &all_types)),
        _ => return Err(Fault::Fault((c.string)("InvalidDeviceAccessCharacteristic").unwrap_or_default())),
    };
    let mut m = rule_members(c, o)?;
    m.push(("AccessLevel", s(&text(o, "AccessLevel"))));
    m.push(("DeviceModelQueryString", model));
    m.push(("DeviceTypeQueryString", ty));
    Ok(obj("DeviceAccessRule:ECP", m))
}

const CLASS_LIST: &str = "Get-ActiveSyncDeviceClass@C:OrganizationConfig";

/// One `DeviceClassPickerObject`; the "All ..." rows have no identity.
fn class_row(identity: Option<String>, ty: (bool, &str), model: (bool, &str)) -> String {
    let mut m = Vec::new();
    if let Some(i) = identity {
        m.push(("Identity", i));
    }
    m.push(("DeviceModel", query_string(model.0, model.1)));
    m.push(("DeviceModelString", s(model.1)));
    m.push(("DeviceType", query_string(ty.0, ty.1)));
    m.push(("DeviceTypeString", s(ty.1)));
    obj("DeviceClassPickerObject:ECP", m)
}

async fn device_classes(c: &Ctx<'_>, a: &Args) -> Result<String, Fault> {
    c.allowed(CLASS_LIST)?;
    // the method reads the filter before the list base class would make an empty one
    let Some(filter) = a.get("filter").filter(|f| f.is_object()) else {
        return Err(Fault::Exception {
            ty: "System.NullReferenceException",
            message: "Object reference not set to an instance of an object.".into(),
            cause: None,
        });
    };
    let wanted = str_of(filter, "DeviceType").unwrap_or_default();
    let group = filter.get("GroupDeviceType").and_then(serde_json::Value::as_bool) == Some(true);
    let mut params = Vec::new();
    if !wanted.is_empty() {
        // not escaped, as the original: a quote in the family is a filter syntax error
        params.push(("Filter", Value::Str(format!("DeviceType -eq '{wanted}'"))));
    }
    let mut r = Results::default();
    let mut rows: Vec<Obj> = c.run(&mut r, "Get-ActiveSyncDeviceClass", params).await.unwrap_or_default();
    if let Some(sort) = a.get("sort").filter(|s| s.is_object()) {
        let prop = str_of(sort, "PropertyName").unwrap_or_default();
        let prop = match prop.as_str() {
            "DeviceTypeString" | "DeviceType" => "DeviceType",
            "DeviceModelString" | "DeviceModel" => "DeviceModel",
            _ => "",
        };
        if !prop.is_empty() {
            rows.sort_by(|x, y| word_cmp(&text(x, prop), &text(y, prop)));
            if sort.get("Direction").and_then(serde_json::Value::as_i64) == Some(1) {
                rows.reverse();
            }
        }
    }
    let (all_models, all_types) = ((c.string)("DeviceModelPickerAll").unwrap_or_default(), (c.string)("DeviceTypePickerAll").unwrap_or_default());
    let mut out = Vec::new();
    if group {
        out.push(class_row(None, (true, &all_types), (true, &all_models)));
    } else if !wanted.is_empty() {
        out.push(class_row(None, (false, &wanted), (true, &all_models)));
    }
    let mut families = std::collections::HashSet::new();
    for o in &rows {
        let (ty, model) = (text(o, "DeviceType"), text(o, "DeviceModel"));
        if group && !families.insert(ty.clone()) {
            continue;
        }
        out.push(class_row(Some(ident(&text(o, "Guid"), &text(o, "Name"))), (false, &ty), (false, &model)));
    }
    Ok(envelope("DeviceClassPickerObjectResults:ECP", &r, &out))
}

fn sort_key(row: &Obj, prop: &str) -> String {
    text(row, prop).to_lowercase()
}

async fn rules_list(c: &Ctx<'_>, a: &Args) -> Result<String, Fault> {
    c.allowed(RULE_LIST)?;
    let mut r = Results::default();
    let mut rows: Vec<Obj> = c.run(&mut r, "Get-ActiveSyncDeviceAccessRule", vec![]).await.unwrap_or_default();
    // `SortOptions`: the client's column and direction (`Name`, `QueryString`, the description columns)
    if let Some(sort) = a.get("sort") {
        let prop = str_of(sort, "PropertyName").unwrap_or_default();
        let prop = match prop.as_str() {
            "CharacteristicDescription" => "Characteristic",
            "AccessLevelDescription" => "AccessLevel",
            "Name" | "QueryString" => prop.as_str(),
            _ => "",
        };
        if !prop.is_empty() {
            let desc = sort.get("Direction").and_then(serde_json::Value::as_i64) == Some(1);
            rows.sort_by_key(|o| sort_key(o, prop));
            if desc {
                rows.reverse();
            }
        }
    }
    let mut out = Vec::new();
    for o in &rows {
        out.push(rule_row(c, o)?);
    }
    Ok(envelope("DeviceAccessRuleRowResults:ECP", &r, &out))
}

async fn rule_get(c: &Ctx<'_>, a: &Args, for_list: bool) -> Result<String, Fault> {
    c.allowed(RULE_GET)?;
    let (raw, _) = a.identity()?;
    let mut r = Results::default();
    let found = c.run(&mut r, "Get-ActiveSyncDeviceAccessRule", vec![("Identity", Value::Str(raw))]).await.and_then(|v| v.into_iter().next());
    let out: Vec<String> = match &found {
        Some(o) if for_list => vec![rule_row(c, o)?],
        Some(o) => vec![rule_full(c, o)?],
        None => Vec::new(),
    };
    Ok(envelope(if for_list { "DeviceAccessRuleRowResults:ECP" } else { "DeviceAccessRuleResults:ECP" }, &r, &out))
}

/// `GetObjectForNew`: a null identity answers null; a device gives its type as the pre-filled family.
async fn rule_data(c: &Ctx<'_>, a: &Args) -> Result<String, Fault> {
    c.allowed(RULE_NEW_DATA)?;
    if a.get("identity").is_none() {
        return Ok("null".into());
    }
    let (raw, _) = a.identity()?;
    let mut r = Results::default();
    let found = c.run(&mut r, "Get-MobileDevice", vec![("Identity", Value::Str(raw))]).await.and_then(|v| v.into_iter().next());
    let out: Vec<String> = found
        .iter()
        .map(|d| {
            obj(
                "NewDeviceAccessRuleData:ECP",
                vec![
                    ("Identity", ident(&text(d, "Guid"), &text(d, "Name"))),
                    ("DeviceModelQueryString", query_string(true, &(c.string)("DeviceModelPickerAll").unwrap_or_default())),
                    ("DeviceTypeQueryString", query_string(false, &text(d, "DeviceType"))),
                ],
            )
        })
        .collect();
    Ok(envelope("NewDeviceAccessRuleDataResults:ECP", &r, &out))
}

fn query_of(j: Option<&serde_json::Value>) -> Option<(bool, String)> {
    let j = j.filter(|v| v.is_object())?;
    Some((j.get("IsWildcard").and_then(serde_json::Value::as_bool).unwrap_or(false), str_of(j, "QueryString").unwrap_or_default()))
}

async fn rule_new(c: &Ctx<'_>, a: &Args) -> Result<String, Fault> {
    c.allowed(RULE_NEW)?;
    let Some(p) = a.get("properties").filter(|v| v.is_object()) else {
        // `properties.DeviceTypeQueryString` on a null object
        return Err(Fault::Exception { ty: "System.NullReferenceException", message: "Object reference not set to an instance of an object.".into(), cause: None });
    };
    let Some(ty) = query_of(p.get("DeviceTypeQueryString")) else { return Err(Fault::Fault((c.string)("DeviceTypeRequired").unwrap_or_default())) };
    let Some(model) = query_of(p.get("DeviceModelQueryString")) else { return Err(Fault::Fault((c.string)("DeviceModelRequired").unwrap_or_default())) };
    let (characteristic, query) = if !ty.0 && model.0 {
        ("DeviceType", ty.1)
    } else if ty.0 && !model.0 {
        ("DeviceModel", model.1)
    } else {
        return Err(Fault::Fault((c.string)("InvalidDeviceAccessCharacteristic").unwrap_or_default()));
    };
    let mut params: Vec<(&str, Value)> = Vec::new();
    if let Some(l) = p.get("AccessLevel") {
        params.push(("AccessLevel", if l.is_null() { Value::Null } else { Value::Str(l.as_str().unwrap_or_default().to_owned()) }));
    }
    params.push(("Characteristic", Value::Str(characteristic.into())));
    params.push(("QueryString", Value::Str(query)));
    let mut r = Results::default();
    let mut out = Vec::new();
    if let Some(v) = c.run(&mut r, "New-ActiveSyncDeviceAccessRule", params).await {
        for o in &v {
            out.push(rule_row(c, o)?);
        }
    }
    Ok(envelope("DeviceAccessRuleRowResults:ECP", &r, &out))
}

async fn rule_set(c: &Ctx<'_>, a: &Args) -> Result<String, Fault> {
    c.allowed(RULE_SET)?;
    let (raw, _) = a.identity()?;
    let Some(props) = a.get("properties").and_then(serde_json::Value::as_object) else { return Err(null_fault("properties")) };
    let mut params: Vec<(&str, Value)> = vec![("Identity", Value::Str(raw.clone()))];
    if let Some(l) = props.get("AccessLevel") {
        params.push(("AccessLevel", if l.is_null() { Value::Null } else { Value::Str(l.as_str().unwrap_or_default().to_owned()) }));
    }
    let mut r = Results::default();
    let ok = c.run(&mut r, "Set-ActiveSyncDeviceAccessRule", params).await.is_some();
    let mut out = Vec::new();
    if ok && let Some(o) = c.run(&mut r, "Get-ActiveSyncDeviceAccessRule", vec![("Identity", Value::Str(raw))]).await.and_then(|v| v.into_iter().next()) {
        out.push(rule_full(c, &o)?);
    }
    Ok(envelope("DeviceAccessRuleRowResults:ECP", &r, &out))
}

async fn rule_remove(c: &Ctx<'_>, a: &Args) -> Result<String, Fault> {
    c.allowed(RULE_REMOVE)?;
    let ids = match a.get("identities") {
        None => return Err(null_fault("identities")),
        Some(j) => id_array(Some(j)).unwrap_or_default(),
    };
    if ids.is_empty() {
        return Err(Fault::Fault("Value cannot be null or empty.\r\nParameter name: identities".into()));
    }
    let mut r = Results::default();
    for raw in ids {
        c.run(&mut r, "Remove-ActiveSyncDeviceAccessRule", vec![("Identity", Value::Str(raw))]).await;
    }
    Ok(base_envelope(&r))
}

// ---- QuarantinedDevices.svc

/// `/Date(<ms>)/` of `DataContractJsonSerializer`.
fn json_date(text: &str) -> Option<String> {
    let t = chrono::NaiveDateTime::parse_from_str(text, "%m/%d/%Y %I:%M:%S %p").ok()?;
    Some(format!("\"\\/Date({})\\/\"", t.and_utc().timestamp_millis()))
}

/// The mailbox of a device: the identity of its grandparent (`Id.Parent.Parent`), `<domain>/<ou>/<name>/ExchangeActiveSyncDevices/<device>`.
fn mailbox_of(device_identity: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = device_identity.split('/').collect();
    if parts.len() < 3 {
        return None;
    }
    let mailbox = parts[..parts.len() - 2].join("/");
    Some((mailbox, parts[parts.len() - 3].to_owned()))
}

async fn quarantined_list(c: &Ctx<'_>) -> Result<String, Fault> {
    c.allowed(DEVICE_LIST)?;
    let mut r = Results::default();
    // `QuarantinedDeviceFilter`: ResultSize 500, the quarantined devices of the ActiveSync clients.
    let devices = c
        .run(
            &mut r,
            "Get-MobileDevice",
            vec![("ResultSize", Value::Int(500)), ("Filter", Value::Str("DeviceAccessState -eq 'Quarantined'".into())), ("ActiveSync", Value::Bool(true)), ("RestApi", Value::Bool(true))],
        )
        .await
        .unwrap_or_default();
        let mut out = Vec::new();
    for d in &devices {
        let (user, first) = (mailbox_of(&text(d, "Identity")).map(|m| m.1).unwrap_or_default(), text(d, "FirstSyncTime"));
        let (shown, date) = if first.is_empty() {
            ((c.string)("NotAvailable").unwrap_or_default(), "\"\\/Date(-62135596800000)\\/\"".to_owned())
        } else {
            (
                c.host.user_date_time(first.clone()).await.unwrap_or(first.clone()),
                json_date(&first).unwrap_or_else(|| "\"\\/Date(-62135596800000)\\/\"".to_owned()),
            )
        };
        out.push(obj(
            "QuarantinedDevice:ECP",
            vec![
                ("Identity", ident(&text(d, "Guid"), &text(d, "Name"))),
                ("DeviceModel", s(&text(d, "DeviceModel"))),
                ("DeviceType", s(&text(d, "DeviceType"))),
                ("FirstSyncDateTime", date),
                ("FirstSyncTime", s(&shown)),
                ("UserName", s(&user)),
            ],
        ));
    }
    Ok(envelope("QuarantinedDeviceResults:ECP", &r, &out))
}

/// The device id joins the mailbox's allowed (blocked) list.
async fn device_list_edit(c: &Ctx<'_>, a: &Args, allow: bool) -> Result<String, Fault> {
    c.allowed(if allow { DEVICE_ALLOW } else { DEVICE_BLOCK })?;
    let ids = match a.get("identities") {
        None => return Err(null_fault("identities")),
        Some(j) => id_array(Some(j)).unwrap_or_default(),
    };
    let (prop, param) = if allow { ("ActiveSyncAllowedDeviceIDs", "ActiveSyncAllowedDeviceIDs") } else { ("ActiveSyncBlockedDeviceIDs", "ActiveSyncBlockedDeviceIDs") };
    let mut r = Results::default();
    for raw in ids {
        let Some(d) = c.run(&mut r, "Get-MobileDevice", vec![("Identity", Value::Str(raw))]).await.and_then(|v| v.into_iter().next()) else { continue };
        let Some((mailbox, _)) = mailbox_of(&text(&d, "Identity")) else { continue };
        let Some(m) = c.run(&mut r, "Get-CASMailbox", vec![("Identity", Value::Str(mailbox.clone()))]).await.and_then(|v| v.into_iter().next()) else { continue };
        let mut ids = list(&m, prop);
        let device_id = text(&d, "DeviceId");
        if !ids.iter().any(|x| x == &device_id) {
            ids.push(device_id);
            c.run(&mut r, "Set-CASMailbox", vec![("Identity", Value::Str(mailbox)), (param, Value::List(ids))]).await;
        }
    }
    Ok(base_envelope(&r))
}

/// Runs one call as the caller, with the control panel's strings.
pub async fn serve(state: &ex_http::AppState, account: &ex_store::Account, dir: Option<&std::path::Path>, culture: &str, svc: &str, method: &str, body: &[u8]) -> Option<Result<String, Fault>> {
    let host = match crate::ddi::LiveHost::new(state, account).await {
        Ok(h) => h,
        Err(e) => {
            tracing::warn!(error = %e, "ECP service: runspace could not be built");
            return Some(Err(Fault::denied()));
        }
    };
    let res = dir.map(crate::resources::Resources::for_dir);
    let culture = culture.to_owned();
    let lookup = move |n: &str| res.as_ref().and_then(|r| r.strings(&culture, "Strings", n));
    call(&Ctx { host: &host, string: &lookup }, svc, method, body).await.transpose()
}
