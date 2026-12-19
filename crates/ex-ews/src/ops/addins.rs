//! Add-in (Apps for Office) operations: `GetAppManifests`, `GetClientExtension`, `SetClientExtension`, `InstallApp`,
//! `UninstallApp`, `DisableApp`, `GetClientAccessToken`, `GetPrivateCatalogAddIns`, `GetLastPrivateCatalogUpdate`,
//! `GetAppMarketplaceUrl`.
//!

use super::{
    extension::{self, Ext, ExtErr, INSTALLED_VERSION, MAX_MANIFEST, format_extension_id, is_guid, parse_version, url_encode},
    misc::single,
    typed_children,
};
use crate::{
    Ctx, Ver,
    error::{EwsError, R},
    xml::{Node, Out},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

/// `InstallAppLockManager`: Exchange refuses a second concurrent request of a user; exmail serializes the read-modify-write of one
/// mailbox's extension table instead.
async fn table_lock(ctx: &Ctx) -> tokio::sync::OwnedMutexGuard<()> {
    static LOCKS: OnceLock<Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
    let m = LOCKS.get_or_init(Default::default).lock().map(|mut g| g.entry(ctx.aid()).or_default().clone()).unwrap_or_default();
    m.lock_owned().await
}

fn net_bool(v: bool) -> &'static str {
    if v { "True" } else { "False" }
}

fn flag(req: &Node, name: &str) -> Option<bool> {
    req.m(name).and_then(|n| crate::xml::parse_bool(&n.text))
}

/// `GetAppManifests` (`Services.Core.GetAppManifests.ExecuteGetAppManifests`): the user's extensions (installed ones and the
/// default extensions with the user's choice applied), filtered by the versions the client supports.
pub async fn get_app_manifests(ctx: &Ctx, req: &Node) -> R<String> {
    let r: R<String> = async {
        // `GetAppManifestsRequest.ApiVersionSupported` / `SchemaVersionSupported` must parse as a `Version`.
        let api = match req.m("ApiVersionSupported") {
            None => vec![1, 0],
            Some(n) => parse_version(&n.text).ok_or_else(|| EwsError::msg("ErrorInvalidRequest", "The apiVersionSupported parameter is invalid. It should be in the form of major version, minor version, separated by '.', for example '2.34'."))?,
        };
        let schema = match req.m("SchemaVersionSupported") {
            None => vec![1, 0],
            Some(n) => parse_version(&n.text).ok_or_else(|| EwsError::msg("ErrorInvalidRequest", "The schemaVersionSupported parameter is invalid. It should be in the form of major version, minor version, separated by '.', for example, '2.34'."))?,
        };
        // `GetRequestedPrivateCatalogAddIns`: the Private Catalog flight is off for an on-premises (enterprise mode)
        // server (`EWS.settings.ini` [PrivateCatalog]).
        if req.m("ExtensionIds").is_some() || req.m("AddIns").is_some() {
            return Err(EwsError::msg("ErrorPrivateCatalogDisabled", "The Private Catalog feature is disabled."));
        }
        // `useE15Sp1Schema` (`ExchangeVersion.Current.Supports(ExchangeV2_6)`, Exchange2013_SP1): `Apps`, else `Manifests`.
        let e15 = ctx.ver >= Ver::V2_6;
        // `IsOutlookMetadataCacheEnabled` (on in enterprise mode) gates the flags of the request.
        let (mut all, mut entitlement, mut manifest, mut custom, mut mandatory) = (false, false, true, false, false);
        if e15 {
            all = flag(req, "IncludeAllInstalledAddIns").unwrap_or(false);
            entitlement = flag(req, "IncludeEntitlementData").unwrap_or(false);
            manifest = flag(req, "IncludeManifestData").unwrap_or(true);
            custom = flag(req, "IncludeCustomAppsData").unwrap_or(false);
            mandatory = ctx.ver >= Ver::V2_81;
        }
        let mobile_only = req.m("FormFactor").is_some_and(|n| n.trimmed().eq_ignore_ascii_case("mobile"));
        let _g = table_lock(ctx).await;
        let table = extension::load_table(ctx).await?;
        let provided = extension::defaults(ctx);
        // `GetUserExtensionDataListWithUpdateCheck`: the schema 1.0 client only gets 1.0 extensions.
        let list = extension::merged(&table, &provided, false, schema == [1, 0]);
        let mut o = Out::new();
        let container = if e15 { "m:Apps" } else { "m:Manifests" };
        o.start(container, &[]);
        for e in list {
            if !((e.kind != "Preinstalled" || e.consent == "Consented") && (!mobile_only || e.mobile) && (e.enabled || all) && api >= e.abs_min_api && schema >= e.schema) {
                continue;
            }
            if !e15 {
                o.el("m:Manifest", &e.encoded_manifest());
                continue;
            }
            o.start("t:App", &[]);
            if entitlement {
                o.start("t:Metadata", &[]);
                o.el("t:ProductId", &e.id);
                o.el("t:EnabledStatus", net_bool(e.enabled));
                o.el("t:ConsentState", &e.consent);
                o.el("t:ExtensionType", e.kind);
                if custom && (e.kind == "Private" || ctx.ver >= Ver::V2016_11_20) {
                    o.el("t:InstalledBy", e.scope);
                }
                if mandatory {
                    o.el("t:IsMandatory", net_bool(e.mandatory));
                }
                o.end("t:Metadata");
            }
            if manifest {
                o.el("t:Manifest", &e.encoded_manifest());
            }
            o.end("t:App");
        }
        if e15 && custom {
            // `InsertCustomAppPolicyElement`: the InClientStorePrivateAddIn flight is off.
            o.start("t:UserMetadata", &[]);
            o.el("t:CustomApps", "False");
            o.end("t:UserMetadata");
        }
        o.end(container);
        Ok(o.finish())
    }
    .await;
    Ok(single("GetAppManifests", r))
}

/// `GetClientExtension` (`Services.Core.GetClientExtension.Execute`): the organization's extensions. exmail has no organization
/// mailbox, so the organization's table is empty and the list is the default extension set.
pub async fn get_client_extension(ctx: &Ctx, req: &Node) -> R<String> {
    let r: R<String> = async {
        let strings = |n: Option<&Node>| -> Vec<String> { n.map(|n| n.children.iter().map(|c| c.text.trim().to_owned()).collect()).unwrap_or_default() };
        let ids = strings(req.m("RequestedExtensionIds"));
        // Both lists of requested extensions at once is an invalid request.
        let office = req.t("RequestedOfficeExtensions").or_else(|| req.m("RequestedOfficeExtensions")).map(|n| !n.children.is_empty()).unwrap_or(false);
        if !ids.is_empty() && office {
            return Err(EwsError::msg("ErrorInvalidRequest", "The request is invalid."));
        }
        let wanted: Vec<String> = ids.iter().map(|i| format_extension_id(i)).collect();
        let user = req.m("UserParameters");
        let user_id = user.and_then(|u| u.attr("UserId")).unwrap_or_default().to_owned();
        let enabled_only = user.and_then(|u| u.attr_bool("EnabledOnly")).unwrap_or(false);
        let named = |name: &str| -> Vec<String> { user.and_then(|u| u.children.iter().find(|c| c.name == name)).map(|n| strings(Some(n)).iter().map(|s| format_extension_id(s)).collect()).unwrap_or_default() };
        let (user_enabled, user_disabled) = (named("UserEnabledExtensions"), named("UserDisabledExtensions"));
        let admin = user.is_none();
        let mut o = Out::new();
        o.start("m:ClientExtensions", &[]);
        for e in extension::defaults(ctx) {
            // `GetClientExtension.ShouldReturnExtension`
            if !wanted.is_empty() && !wanted.contains(&e.id) {
                continue;
            }
            if !admin {
                if user_id.is_empty() {
                    continue;
                }
                if enabled_only && !(e.mandatory || if e.enabled_by_default { !user_disabled.contains(&e.id) } else { user_enabled.contains(&e.id) }) {
                    continue;
                }
            }
            let (avail, mand, def) = (e.enabled.to_string(), e.mandatory.to_string(), e.enabled_by_default.to_string());
            let mut attrs: Vec<(&str, &str)> = vec![("IsAvailable", &avail), ("IsMandatory", &mand), ("IsEnabledByDefault", &def), ("ProvidedTo", "Everyone"), ("Type", e.kind), ("Scope", e.scope), ("AppStatus", &e.app_status)];
            if ctx.ver >= Ver::V2_68
                && let Some(t) = &e.installed_date_time
            {
                attrs.push(("InstalledDateTime", t));
            }
            o.start("t:ClientExtension", &attrs);
            o.el("t:Manifest", &e.encoded_manifest());
            o.end("t:ClientExtension");
        }
        o.end("m:ClientExtensions");
        Ok(o.finish())
    }
    .await;
    Ok(single("GetClientExtension", r))
}

/// `SetClientExtension` (`Services.Core.SetClientExtension.Execute`): per action, an uninstall or configuration of an
/// extension the organization does not have is `ExtensionNotFound`.
pub async fn set_client_extension(_ctx: &Ctx, req: &Node) -> R<String> {
    let actions = typed_children(req.m("Actions"));
    if actions.is_empty() {
        return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the element Actions is empty."));
    }
    let mut o = Out::new();
    super::open(&mut o, "SetClientExtension");
    for a in actions {
        let r: R<String> = async {
            let action = a.attr("ActionId").unwrap_or_default();
            let id = a.attr("ExtensionId").unwrap_or_default();
            match action {
                "Install" => Err(EwsError::msg("ErrorInvalidOperation", "The operation SetClientExtension is not supported by this server for Install.")),
                "Uninstall" | "Configure" => Err(extension_error(id)),
                _ => Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the attribute ActionId is invalid.")),
            }
        }
        .await;
        super::message(&mut o, "SetClientExtensionResponseMessage", r);
    }
    super::close(&mut o, "SetClientExtension");
    Ok(o.finish())
}

/// The organization table has no entry for the id: an id that is no GUID, else an extension the table does not hold.
fn extension_error(id: &str) -> EwsError {
    let formatted = format_extension_id(id);
    if !is_guid(&formatted) {
        return EwsError::msg("ErrorInvalidExtensionId", "The app doesn't have a valid identifier.");
    }
    EwsError::msg("ErrorExtensionNotFound", format!("The app {formatted} can't be found."))
}

/// `UninstallApp` (`Services.Core.UninstallApp.InternalExecute` -> `InstalledExtensionTable.UninstallExtension` / `RemoveExtension`).
pub async fn uninstall_app(ctx: &Ctx, req: &Node) -> R<String> {
    let r: R<String> = async {
        let id = req.m("ID").ok_or_else(|| EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the element ID is missing."))?;
        let formatted = format_extension_id(&id.text);
        if !is_guid(&formatted) {
            return Err(EwsError::msg("ErrorInvalidExtensionId", "The app doesn't have a valid identifier."));
        }
        let _g = table_lock(ctx).await;
        let mut table = extension::load_table(ctx).await?;
        if table.record_of(&formatted).is_none() {
            return Err(EwsError::msg("ErrorExtensionNotFound", format!("The app {formatted} can't be found.")));
        }
        // A provided (default) extension cannot be removed, only disabled.
        if extension::defaults(ctx).iter().any(|p| p.id == formatted) {
            return Err(EwsError::msg("ErrorCannotUninstallProvidedExtensions", format!("The app with the ID {formatted} is managed by the administrator for your organization and can't be uninstalled.")));
        }
        table.remove_where(&|r| r.child_text("ExtensionId").is_some_and(|i| i.eq_ignore_ascii_case(&formatted)));
        extension::save_table(ctx, &table).await?;
        Ok(String::new())
    }
    .await;
    Ok(single("UninstallApp", r))
}

/// `DisableApp` (`Services.Core.DisableApp.ExecuteInternal` -> `InstalledExtensionTable.DisableExtension`): `DisableExtension`
/// throws for an id that is no GUID (an `OwaExtensionOperationException` without an error kind, so `ErrorInternalServerError`);
/// an unknown id is `ErrorExtensionNotFound` with the id as sent.
pub async fn disable_app(ctx: &Ctx, req: &Node) -> R<String> {
    let r: R<String> = async {
        let id = req.m("ID").ok_or_else(|| EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the element ID is missing."))?;
        let reason = req.m("DisableReason").map(|n| n.trimmed()).unwrap_or_default();
        if !matches!(reason, "NoReason" | "OutlookClientPerformance" | "OWAClientPerformance" | "MobileClientPerformance") {
            return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the element DisableReason is invalid."));
        }
        let formatted = format_extension_id(&id.text);
        if !is_guid(&formatted) {
            return Err(EwsError::msg("ErrorInternalServerError", "The app doesn't have a valid identifier."));
        }
        let _g = table_lock(ctx).await;
        let mut table = extension::load_table(ctx).await?;
        let provided = extension::defaults(ctx);
        let p = provided.iter().find(|p| p.id == formatted);
        if p.is_some_and(|p| p.mandatory) {
            return Err(EwsError::msg("ErrorCannotDisableMandatoryExtension", "This app is managed by organization administrators and end users don't have permission to disable it."));
        }
        // `ConfigureLocalExtension`: the record of the extension, or a manifest-less one that holds the choice for a default.
        let status = if reason == "OutlookClientPerformance" { "4.1" } else { "4.0" };
        let set = |r: &mut extension::El| {
            r.set_child_text("enabled", "False");
            r.set_child_text("disablereason", reason);
            r.set_child_text("appstatus", status);
        };
        if !table.configure(&formatted, &mut |r| set(r)) {
            if p.is_none() {
                return Err(EwsError::msg("ErrorExtensionNotFound", format!("Extension ID {} can't be found.", id.text)));
            }
            let mut rec = extension::El::new("Extension");
            rec.push_text_child("ExtensionId", &formatted);
            set(&mut rec);
            table.push(rec);
        }
        extension::save_table(ctx, &table).await?;
        Ok(String::new())
    }
    .await;
    Ok(single("DisableApp", r))
}

/// `DateTime.UtcNow.Ticks`.
fn utc_ticks() -> String {
    let now = chrono::Utc::now();
    (now.timestamp() * 10_000_000 + i64::from(now.timestamp_subsec_nanos()) / 100 + 621_355_968_000_000_000).to_string()
}

/// `InstallApp` (`Services.Core.InstallApp.ExecuteInternal` -> `InstalledExtensionTable.InstallExtension`): validates the manifest
/// and stores it in the user's `ExtensionMasterTable`. Not ported: manifests from `ManifestUrl` and the Office store
/// (`MarketplaceAssetId`) are not downloaded.
pub async fn install_app(ctx: &Ctx, req: &Node) -> R<String> {
    let r: R<String> = async {
        let text = |n: &str| req.m(n).map(|x| x.text.trim().to_owned()).filter(|s| !s.is_empty());
        let (manifest, asset, market, url) = (text("Manifest"), text("MarketplaceAssetId"), text("MarketplaceContentMarket"), text("ManifestUrl"));
        // The constructor needs one of the three sources.
        if manifest.is_none() && asset.is_none() && url.is_none() {
            return Err(EwsError::msg("ErrorInvalidArgument", "The request is invalid."));
        }
        if ctx.ver >= Ver::V2_58 {
            if asset.is_some() && market.is_none() {
                return Err(EwsError::msg("ErrorInvalidArgument", "The request is invalid."));
            }
            if manifest.is_some() && asset.is_some() {
                return Err(EwsError::msg("ErrorInvalidArgument", "Both asset Id and manifest cannot be specified at the same time. Please specify one or the other."));
            }
        }
        let Some(b64) = manifest else {
            return Err(EwsError::msg("ErrorCannotDownloadExtensionManifest", "The extension manifest cannot be retrieved for installation."));
        };
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()).map_err(|_| EwsError::from(ExtErr::internal("The input is not a valid Base-64 string as it contains a non-base 64 character, more than two padding characters, or an illegal character among the padding characters.")))?;
        if bytes.len() > MAX_MANIFEST {
            return Err(ExtErr::internal(format!("This app can't be installed. The manifest file for this app is too large. It must be smaller than {} KB.", MAX_MANIFEST / 1024)).into());
        }
        let mut ext = extension::parse_manifest(&bytes, "User", "Private")?;
        ext.installed_date_time = Some(utc_ticks());
        ext.installed_by_version = INSTALLED_VERSION.to_owned();
        let _g = table_lock(ctx).await;
        let mut table = extension::load_table(ctx).await?;
        // `AddExtension`
        if ext.version.is_none() {
            return Err(ExtErr::internal("This app can't be installed because its version number must contain a decimal value (for example, 1.0).").into());
        }
        if extension::defaults(ctx).iter().any(|p| p.id == ext.id) {
            return Err(ExtErr::internal("The app you're trying to install has the same ID as a default app. You can't overwrite a default app.").into());
        }
        // `ReplaceExtension`: an installed extension of the id is replaced and keeps its state.
        let old = extension::table_extensions(&table).into_iter().find(|e| e.id == ext.id);
        let first = old.is_none();
        if let Some(old) = old {
            ext.enabled = old.enabled;
            ext.disable_reason = old.disable_reason;
            ext.app_status = old.app_status;
        }
        let id = ext.id.clone();
        table.remove_where(&|r| r.child_text("ExtensionId").is_some_and(|i| i.eq_ignore_ascii_case(&id)));
        let mut rec = extension::record_of(&ext, true);
        if !ext.app_status.is_empty() {
            rec.push_text_child("appstatus", &ext.app_status);
        }
        table.push(rec);
        table.size = table.to_bytes().len();
        extension::check_table_size(&table)?;
        extension::save_table(ctx, &table).await?;
        let mut o = Out::new();
        if ctx.ver >= Ver::V2_58 {
            o.el("m:WasFirstInstall", if first { "true" } else { "false" });
        }
        if ctx.ver >= Ver::V2_80 {
            o.start("m:Extension", &[]);
            o.el("t:Id", &ext.id);
            o.el("t:Enabled", if ext.enabled { "true" } else { "false" });
            o.el("t:ConsentState", &ext.consent);
            o.el("t:Type", ext.kind);
            o.el("t:LicenseStatus", "Free");
            o.el("t:ProviderName", &ext.provider);
            if let Some(u) = &ext.icon_url {
                o.el("t:IconUrl", u);
            }
            if let Some(u) = &ext.hi_icon_url {
                o.el("t:HighResolutionIconUrl", u);
            }
            o.el("t:DisplayName", &ext.display_name);
            o.el("t:Description", &ext.description);
            o.el("t:Requirements", ext.caps_name());
            o.el("t:Version", &ext.version_str);
            o.end("m:Extension");
        }
        Ok(o.finish())
    }
    .await;
    Ok(single("InstallApp", r))
}

/// `GetClientAccessToken` (`Services.Core.GetClientAccessToken`): one response message per request. exmail has no token-signing
/// key, so a token is never issued: the requests Exchange refuses are refused the same way, the others answer
/// `ErrorInvalidClientAccessTokenRequest`.
pub async fn get_client_access_token(ctx: &Ctx, req: &Node) -> R<String> {
    let reqs = typed_children(req.m("TokenRequests"));
    if reqs.is_empty() {
        return Err(EwsError::msg("ErrorSchemaValidation", "The request failed schema validation: the element TokenRequests is empty."));
    }
    let enabled: Option<Vec<Ext>> = match extension::load_table(ctx).await {
        Ok(t) => Some(extension::merged(&t, &extension::defaults(ctx), true, false)),
        Err(_) => None,
    };
    let mut o = Out::new();
    super::open(&mut o, "GetClientAccessToken");
    for t in reqs {
        let id = t.t_text("Id").unwrap_or_default().trim().to_owned();
        let kind = t.t_text("TokenType").unwrap_or_default().trim().to_owned();
        let invalid = |m: &str| EwsError::msg("ErrorInvalidClientAccessTokenRequest", m);
        let r: R<String> = match kind.as_str() {
            "CallerIdentity" | "ExtensionCallback" | "ScopedToken" | "ExtensionRestApiCallback" => {
                let fid = format_extension_id(&id);
                match enabled.as_ref().and_then(|l| l.iter().find(|e| e.id == fid)) {
                    None => Err(invalid("The token for this extension could not be retrieved.")),
                    Some(e) => {
                        let allowed = match kind.as_str() {
                            "ExtensionCallback" => e.caps == 2,
                            "ScopedToken" | "ExtensionRestApiCallback" => e.caps >= 1,
                            _ => true,
                        };
                        if !allowed {
                            Err(if ctx.ver >= Ver::V2017_05_24 { EwsError::msg("ErrorUnauthorizedClientAccessTokenRequest", "The caller does not have enough permission for this token request.") } else { invalid("The caller does not have enough permission for this token request.") })
                        } else if kind == "ScopedToken" && t.t_text("Scope").is_none_or(|s| s.trim().is_empty()) {
                            Err(invalid("The scoped token does not contain a valid scope."))
                        } else {
                            Err(invalid("The token for this extension could not be retrieved."))
                        }
                    }
                }
            }
            "Connectors" | "Loki" | "DesktopOutlook" => Err(invalid("The token for this extension could not be retrieved.")),
            _ => Err(invalid("The given id or token type was not found.")),
        };
        super::message(&mut o, "GetClientAccessTokenResponseMessage", r);
    }
    super::close(&mut o, "GetClientAccessToken");
    Ok(o.finish())
}

/// `GetPrivateCatalogAddIns` (`Services.Core.GetPrivateCatalogAddIns`): the Private Catalog flight is off for an on-premises
/// (enterprise mode) server (`EWS.settings.ini` [PrivateCatalog]).
pub async fn get_private_catalog_addins(_ctx: &Ctx, _req: &Node) -> R<String> {
    Ok(single("GetPrivateCatalogAddIns", Err(EwsError::msg("ErrorPrivateCatalogDisabled", "The Private Catalog feature is disabled."))))
}

/// `GetLastPrivateCatalogUpdate`: as `GetPrivateCatalogAddIns`.
pub async fn get_last_private_catalog_update(_ctx: &Ctx, _req: &Node) -> R<String> {
    Ok(single("GetLastPrivateCatalogUpdate", Err(EwsError::msg("ErrorPrivateCatalogDisabled", "The Private Catalog feature is disabled."))))
}

/// `ExtensionData.GetSupportedExchangeVersionForSchemaVersion` / `...ForApiVersion`.
fn omex_version(v: &[u32], schema: bool) -> &'static str {
    const CURRENT: &str = "15d01d0990d000";
    match (v, schema) {
        ([1, 0], _) => "15d00d0516d032",
        (_, true) => CURRENT,
        ([1, 1], false) => "15d01d0110d000",
        ([1, 2], false) => "15d01d0135d000",
        ([1, 3], false) => "15d01d0225d000",
        ([1, 4], false) => "15d01d0448d000",
        _ => CURRENT,
    }
}

/// `GetAppMarketplaceUrl` (`Services.Core.GetAppMarketplaceUrl.Execute` / `ExtensionData.GetClientExtensionMarketplaceUrl`).
// The on-premises answer is built for a user with the default role assignment policy (MyMarketplaceApps and
// MyReadWriteMailboxApps) and the organization's AppsForOfficeEnabled default (true); the landing page is the
// `MarketplaceLandingPageUrl` default, the mailbox culture is en-US.
pub async fn get_app_marketplace_url(ctx: &Ctx, req: &Node) -> R<String> {
    let r: R<String> = async {
        let version_of = |name: &str, msg: &str| -> R<Vec<u32>> {
            match req.m(name) {
                None => Ok(vec![1, 0]),
                Some(n) => parse_version(&n.text).ok_or_else(|| EwsError::msg("ErrorInvalidRequest", msg)),
            }
        };
        let api = version_of("ApiVersionSupported", "The apiVersionSupported parameter is invalid. It should be in the form of major version, minor version, separated by '.', for example '2.34'.")?;
        let schema = version_of("SchemaVersionSupported", "The schemaVersionSupported parameter is invalid. It should be in the form of major version, minor version, separated by '.', for example, '2.34'.")?;
        let host = ctx.state.config.hostname.to_ascii_lowercase();
        let address = ctx.caller.primary_address.clone();
        let realm = address.rsplit_once('@').map(|(_, d)| d.to_owned()).unwrap_or_default();
        // `ExtensionDataHelper.GetDeploymentId`: the default accepted domain, else the sender's domain.
        let deployment = ctx.state.config.domains.first().cloned().unwrap_or_else(|| realm.clone());
        // `GenerateFullEncodedOfficeCallbackUrl`: the OWA url with the `path` query, then realm and deployId, all encoded.
        let mut callback = format!("https://{host}/owa/?path={}", url_encode("/options/manageapps/action/installFromURL.slab"));
        for (k, v) in [("realm", realm.as_str()), ("deployId", deployment.as_str())] {
            if !v.trim().is_empty() {
                callback.push_str(&format!("{}{k}={}", url_encode("&"), url_encode(v)));
            }
        }
        let callback = url_encode(&callback);
        let (a, b) = (omex_version(&schema, true), omex_version(&api, false));
        let supported = if a >= b { b } else { a };
        // `OutlookMetadataCache` is on in enterprise mode, `InClientStore` is a flight.
        let url = format!(
            "https://o15.officeredir.microsoft.com/r/rlidMktplcExchRedirect?app=outlook.exe&ver=15&clid=1033&p1={supported}&p2=4&p3=business&p4=HP&p5=0&Scope=3&CallBackURL={callback}&DeployId={deployment}&OutlookMetaDataCache=true"
        );
        let mut o = Out::new();
        o.el("m:AppMarketplaceUrl", &url);
        // `GetConnectorsManagementUrl`: from V2016_12_27 on (no flight sets a feature: only `MailboxType`, `Category`, `upn`).
        if ctx.ver >= Ver::V2016_12_27 {
            o.el("m:ConnectorsManagementUrl", &format!("https://outlook.office.com/connectors/?MailboxType=User&Category=Mail&upn={address}"));
        }
        Ok(o.finish())
    }
    .await;
    Ok(single("GetAppMarketplaceUrl", r))
}
