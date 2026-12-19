//! `GetExtensibilityContext`: the add-ins the mailbox has installed, as OWA's add-in host reads them.
//!
//! The list is the one EWS `GetAppManifests` serves (`ex-ews` `ops/extension.rs`: the user's installed extensions followed by
//! the default extensions of `[owa] client_dir`, the user's enable/disable choice applied); this module converts each manifest to
//! the `Extension` object the way `GetExtensibilityContext.TryCreateExtension` does with the `SchemaParser` of the manifest's
//! schema (1.0 and 1.1 form settings and activation rules).
//!
//! Open: the `VersionOverrides` part of a manifest (`ExtensionPointCollection`, and the compose command button a 1.1 `ItemEdit`
//! form becomes for a client that sends `ClientOverrideVersion`) is not converted (`ExtensionPointCollection` stays null and such
//! a form is left out of `FormSettingsList`); `Settings` is `{}` because exmail has no extension settings storage; the
//! `MinApiVersion` filter is `GetAppManifests`' absolute minimum.

use base64::Engine as _;
use crate::{Req, ewsjson::{Dom, parse_xml}};
use ex_store::Account;
use serde_json::{Value, json};

const NS: &str = "xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"";

/// One installed extension: its manifest and the state `GetAppManifests` reports.
struct Installed {
    manifest: Dom,
    enabled: bool,
    consent: i64,
    kind: i64,
    scope: i64,
    mandatory: bool,
}

fn child<'a>(d: &'a Dom, name: &str) -> Option<&'a Dom> {
    d.children.iter().find(|c| c.name == name)
}

fn text<'a>(d: &'a Dom, name: &str) -> &'a str {
    child(d, name).map_or("", |c| c.text.trim())
}

/// `ExtensionDataHelper.TryGetNameSpaceStrippedAttributeValue` of `xsi:type`.
fn xsi_type(d: &Dom) -> Option<&str> {
    let v = d.attr("type")?;
    let v = v.rsplit(':').next().unwrap_or(v);
    (!v.is_empty()).then_some(v)
}

fn xml_bool(s: Option<&str>) -> bool {
    s.is_some_and(|v| v.trim().eq_ignore_ascii_case("true") || v.trim() == "1")
}

/// `SchemaParser.GetLocaleAwareNodeValue`: the `DefaultValue`, or the `Override` of the user's locale, or of its closest
/// neutral ancestor.
fn locale_aware(node: &Dom, user: &str) -> Option<String> {
    let mut result = node.attr("DefaultValue")?.to_owned();
    let mut distance = 100;
    for o in node.children.iter().filter(|c| c.name == "Override") {
        let (Some(locale), Some(value)) = (o.attr("Locale"), o.attr("Value")) else { continue };
        if locale.eq_ignore_ascii_case(user) {
            return Some(value.to_owned());
        }
        // A neutral culture ("en") is an ancestor of "en-US" at distance 1.
        if !locale.contains('-') && user.len() > locale.len() && user[..locale.len()].eq_ignore_ascii_case(locale) && user[locale.len()..].starts_with('-') {
            let d = user[locale.len() + 1..].matches('-').count() + 1;
            if d < distance {
                distance = d;
                result = value.to_owned();
            }
        }
    }
    Some(result)
}

fn setting(manifest: &Dom, name: &str, user: &str) -> Option<String> {
    child(manifest, name).and_then(|n| locale_aware(n, user))
}

fn find_first<'a>(d: &'a Dom, name: &str) -> Option<&'a Dom> {
    if d.name == name {
        return Some(d);
    }
    d.children.iter().find_map(|c| find_first(c, name))
}

/// `SchemaParser.GetFormSettings` for one form factor: the `ItemRead` then the `ItemEdit` form.
fn form_settings(manifest: &Dom, form_factor: i64, user: &str) -> Vec<Value> {
    let settings_name = match form_factor {
        1 => "PhoneSettings",
        2 => "TabletSettings",
        3 => "DesktopSettings",
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for (kind, type_name) in [(0, "ItemRead"), (1, "ItemEdit")] {
        // SchemaParser1_1.GetFormSettingsParentNode (the `Form` of `FormSettings` with that `xsi:type`).
        let parent = match child(manifest, "FormSettings") {
            Some(fs) => fs.children.iter().find(|f| xsi_type(f) == Some(type_name)),
            None if kind == 0 => Some(manifest),
            None => None,
        };
        let Some(parent) = parent else { continue };
        if let Some(f) = form_settings_of(parent, settings_name, user) {
            out.push(json!({"SettingsType": kind, "SourceLocation": f.0, "RequestedHeight": f.1}));
        }
    }
    out
}

fn form_settings_of(parent: &Dom, settings_name: &str, user: &str) -> Option<(String, i64)> {
    let (mut height, mut source) = (0i64, None);
    for s in parent.children.iter().filter(|c| c.name == settings_name) {
        for c in &s.children {
            match c.name.as_str() {
                "SourceLocation" => source = locale_aware(c, user),
                "RequestedHeight" => height = c.text.trim().parse().unwrap_or(height),
                _ => {}
            }
        }
    }
    source.filter(|s| !s.trim().is_empty()).map(|s| (s, height))
}

/// `SchemaParser.TryCreateActivationRuleInternal`.
fn activation_rule(node: &Dom) -> Option<Value> {
    let ty = xsi_type(node)?;
    let enum_attr = |name: &str, names: &[&str]| node.attr(name).and_then(|v| names.iter().position(|n| *n == v)).map(|p| p as i64 + 1);
    let highlight = || -> Option<i64> {
        match node.attr("Highlight") {
            None => Some(3),
            Some(v) => ["all", "first", "none", "default"].iter().position(|n| n.eq_ignore_ascii_case(v)).map(|p| p as i64),
        }
    };
    match ty.to_ascii_lowercase().as_str() {
        "itemis" => {
            let item_type = enum_attr("ItemType", &["Message", "Appointment"])?;
            let form_type = node.attr("FormType").and_then(|v| ["Edit", "Read", "ReadOrEdit"].iter().position(|n| *n == v)).map_or(2, |p| p as i64 + 1);
            let mut o = json!({"__type": "ItemIsRule:#Exchange", "Type": "ItemIs", "ItemType": item_type, "FormType": form_type, "ItemClass": node.attr("ItemClass")});
            if xml_bool(node.attr("IncludeSubClasses")) {
                o["IncludeSubClasses"] = json!(true);
            }
            Some(o)
        }
        "itemhasknownentity" => {
            let entity = enum_attr("EntityType", &["MeetingSuggestion", "TaskSuggestion", "Address", "Url", "PhoneNumber", "EmailAddress", "Contact"])?;
            Some(json!({"__type": "ItemHasKnownEntityRule:#Exchange", "Type": "ItemHasKnownEntity", "EntityType": entity, "FilterName": node.attr("FilterName"),
                "RegExFilter": node.attr("RegExFilter"), "IgnoreCase": xml_bool(node.attr("IgnoreCase")), "Highlight": highlight()?}))
        }
        "itemhasregularexpressionmatch" => {
            let prop = enum_attr("PropertyName", &["Subject", "BodyAsPlaintext", "BodyAsHTML", "SenderSMTPAddress"])?;
            Some(json!({"__type": "ItemHasRegularExpressionMatchRule:#Exchange", "Type": "ItemHasRegularExpressionMatch", "RegExName": node.attr("RegExName"),
                "RegExValue": node.attr("RegExValue"), "PropertyName": prop, "IgnoreCase": xml_bool(node.attr("IgnoreCase")), "Highlight": highlight()?}))
        }
        "itemhasattachment" => Some(json!({"__type": "ItemHasAttachmentRule:#Exchange", "Type": "ItemHasAttachment"})),
        "rulecollection" if !node.children.is_empty() => {
            // The array has one slot per child element; a child that is no rule leaves its slot null.
            let rules: Vec<Value> = node.children.iter().map(|c| if c.name == "Rule" { activation_rule(c).unwrap_or(Value::Null) } else { Value::Null }).collect();
            Some(json!({"__type": "CollectionRule:#Exchange", "Type": "Collection", "Mode": node.attr("Mode").unwrap_or("Or"), "Rules": rules}))
        }
        _ => None,
    }
}

/// `Uri.GetLeftPart(UriPartial.Authority)` of an absolute URL.
fn authority(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let host = rest.split(['/', '?', '#']).next().filter(|h| !h.is_empty())?;
    Some(format!("{}://{host}", scheme.to_ascii_lowercase()))
}

fn all_source_locations(manifest: &Dom, user: &str, out: &mut Vec<String>) {
    for ff in 1..=3 {
        for f in form_settings(manifest, ff, user) {
            if let Some(a) = f["SourceLocation"].as_str().and_then(authority) {
                out.push(a);
            }
        }
    }
}

/// `GetExtensibilityContext.TryCreateExtension` for the schema 1.0/1.1 parts; `None` when Exchange skips the extension.
fn create_extension(x: &Installed, form_factor: i64, user: &str) -> Option<Value> {
    let m = &x.manifest;
    let forms = form_settings(m, form_factor, user);
    if forms.is_empty() {
        return None;
    }
    let rule = child(m, "Rule").and_then(activation_rule);
    // `TryGetActivationRule` is false for a manifest whose `Rule` does not convert (or has none).
    let rule = rule?;
    let caps = ["Restricted", "ReadItem", "ReadWriteMailbox", "ReadWriteItem"].iter().position(|n| n.eq_ignore_ascii_case(text(m, "Permissions"))).unwrap_or(0);
    let mut domains: Vec<String> = Vec::new();
    let mut push = |d: String| {
        if !domains.iter().any(|x| x.eq_ignore_ascii_case(&d)) {
            domains.push(d);
        }
    };
    if let Some(ad) = child(m, "AppDomains") {
        for d in ad.children.iter().filter(|c| c.name == "AppDomain" && !c.text.trim().is_empty()) {
            push(d.text.clone());
        }
    }
    let mut origins = Vec::new();
    all_source_locations(m, user, &mut origins);
    for o in origins {
        push(o);
    }
    let id = text(m, "Id").to_ascii_lowercase().trim_matches(['{', '}']).to_owned();
    let token_id = find_first(m, "SourceLocation").and_then(|s| s.attr("DefaultValue")).unwrap_or("").to_owned();
    let type_names = ["Default", "Private", "MarketPlace", "Preinstalled", "PrivateCatalog", "MarketplacePrivateCatalog"];
    let scope_names = ["None", "User", "Organization", "Default"];
    let mut o = json!({
        "Id": id, "Version": text(m, "Version"), "DisplayName": setting(m, "DisplayName", user), "Description": null,
        "ConsentState": x.consent, "ConsentMetadata": null, "MarketplaceContentMarket": null, "MarketplaceAssetID": null,
        "ProviderName": text(m, "ProviderName"),
        "IconUrl": setting(m, "IconUrl", user).unwrap_or_default(), "HighResolutionIconUrl": setting(m, "HighResolutionIconUrl", user).unwrap_or_default(),
        "Origin": x.scope, "OriginString": scope_names[x.scope as usize], "Type": x.kind, "TypeString": type_names[x.kind as usize],
        "AppStatus": null, "AppDomains": domains, "EndNodeUrl": null, "LicenseType": 0,
        "Rule": rule, "RequestedCapabilities": caps, "DisableEntityHighlighting": false, "AutoLaunchPriority": -1,
        "FormSettingsList": forms, "Enabled": x.enabled, "LicenseStatus": 0, "TrialExpirationDate": null,
        "ExtensionPointCollection": null, "IsMandatory": x.mandatory,
        // `LoadSettings`: no stored settings read as `{}`.
        "Settings": "{}",
    });
    // `EmitDefaultValue = false`
    if !token_id.is_empty() {
        o["AuthTokenId"] = json!(token_id);
    }
    Some(o)
}

/// The installed extensions (`GetAppManifests` as the add-in host asks for them).
async fn installed(r: &Req, acct: &Account, include_disabled: bool, api: &str) -> Vec<Installed> {
    let api = if api.chars().all(|c| c.is_ascii_digit() || c == '.') && !api.is_empty() { api } else { "1.3" };
    let xml = format!(
        "<m:GetAppManifests {NS}><m:ApiVersionSupported>{api}</m:ApiVersionSupported><m:SchemaVersionSupported>99.0</m:SchemaVersionSupported>\
         <m:IncludeAllInstalledAddIns>{include_disabled}</m:IncludeAllInstalledAddIns><m:IncludeEntitlementData>true</m:IncludeEntitlementData>\
         <m:IncludeManifestData>true</m:IncludeManifestData><m:IncludeCustomAppsData>true</m:IncludeCustomAppsData></m:GetAppManifests>"
    );
    let Ok(out) = ex_ews::run_operation(r.state.clone(), acct.clone(), "V2017_07_11", xml.as_bytes()).await else { return Vec::new() };
    let Ok(dom) = parse_xml(&out) else { return Vec::new() };
    let Some(apps) = find_first(&dom, "Apps") else { return Vec::new() };
    let mut list = Vec::new();
    for app in apps.children.iter().filter(|a| a.name == "App") {
        let Some(manifest) = child(app, "Manifest") else { continue };
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(manifest.text.trim()) else { continue };
        let Ok(manifest) = parse_xml(&String::from_utf8_lossy(&bytes)) else { continue };
        let meta = child(app, "Metadata");
        let m = |n: &str| meta.map_or("", |d| text(d, n));
        let kind = match m("ExtensionType") {
            "Private" => 1,
            _ => 0,
        };
        let scope = match m("InstalledBy") {
            "User" => 1,
            "Default" => 3,
            _ => {
                if kind == 1 {
                    1
                } else {
                    3
                }
            }
        };
        let consent = match m("ConsentState") {
            "Consented" => 2,
            "NotConsented" => 1,
            _ => 0,
        };
        list.push(Installed { manifest, enabled: m("EnabledStatus").eq_ignore_ascii_case("true"), consent, kind, scope, mandatory: m("IsMandatory").eq_ignore_ascii_case("true") });
    }
    list
}

/// The `Extensions` of the context.
pub(crate) async fn extensions(r: &Req, acct: &Account, req: &Value) -> Vec<Value> {
    let p = req.get("request").unwrap_or(&Value::Null);
    let form_factor = match &p["FormFactor"] {
        Value::Number(n) => n.as_i64().unwrap_or(0),
        Value::String(s) => ["Mobile", "Tablet", "Desktop"].iter().position(|n| n.eq_ignore_ascii_case(s)).map_or(0, |i| i as i64 + 1),
        _ => 0,
    };
    let include_disabled = p["IncludeDisabledExtensions"].as_bool().unwrap_or(false);
    let api = p["ApiVersionSupported"].as_str().unwrap_or("1.3");
    let user = crate::regional::load(&r.state, acct).await;
    let user = user.culture_or_default().to_owned();
    installed(r, acct, include_disabled, api).await.iter().filter(|x| x.enabled || include_disabled).filter_map(|x| create_extension(x, form_factor, &user)).collect()
}
