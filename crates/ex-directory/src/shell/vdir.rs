//! `Get-`/`Set-` `AutodiscoverVirtualDirectory`, `WebServicesVirtualDirectory`, `OabVirtualDirectory` and
//! `MapiVirtualDirectory`: the OAuth setting of the directory, which the HTTP front end acts on (see
//! `ex_http::oauth`). `Get-ActiveSyncVirtualDirectory` shows the one directory the server has; Exchange's
//! `Set-ActiveSyncVirtualDirectory` has no OAuth parameter (the module stays on); here it only has `ClientCertAuth`.
//!
//!
//! `-InternalUrl` / `-ExternalUrl` (`SetVirtualDirectory.PrepareDataObject`: only the given ones change, `$null` removes):
//! the value is what Autodiscover and the other places hand out (`ex_store::VdirUrls`); it does not change what the server
//! listens on, as in Exchange. A directory whose URL was never set shows `https://<hostname><path>` on both sides.
//!
//! Differences: there is no IIS, so only the OAuth module is switched; the other methods of `IISAuthenticationMethods`
//! are stored and shown but the server's Windows and Basic offers do not follow them. There are no Back End directories.

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out};
use ex_store::{MAPI_DEFAULT_IIS_METHODS, VdirSide, VdirUrls};
use url::Url;

/// The virtual directories: store key and IIS name.
const VDIRS: &[(&str, &str)] = &[
    ("autodiscover", "Autodiscover (Default Web Site)"),
    ("ews", "EWS (Default Web Site)"),
    ("oab", "OAB (Default Web Site)"),
    ("mapi", "mapi (Default Web Site)"),
    ("activesync", "Microsoft-Server-ActiveSync (Default Web Site)"),
    ("ecp", "ecp (Default Web Site)"),
];

use super::specs::AUTH_METHOD;

const VIEW: &[&str] = &["Name", "Server"];

fn server(ctx: &Ctx<'_>) -> String {
    ctx.env.hostname.split('.').next().unwrap_or(&ctx.env.hostname).to_ascii_uppercase()
}

fn name_of(key: &str) -> &'static str {
    VDIRS.iter().find(|(k, _)| *k == key).map_or("", |(_, n)| n)
}

fn identity(ctx: &Ctx<'_>, key: &str) -> String {
    format!("{}\\{}", server(ctx), name_of(key))
}

fn matches(ctx: &Ctx<'_>, key: &str, ident: &str) -> bool {
    let i = ident.trim();
    i.eq_ignore_ascii_case(name_of(key)) || i.eq_ignore_ascii_case(&identity(ctx, key)) || i.eq_ignore_ascii_case(&guid(ctx, key))
}

pub(super) fn is_guid(ctx: &Ctx<'_>, key: &str, ident: &str) -> bool {
    ident.eq_ignore_ascii_case(&guid(ctx, key))
}

/// The directory's object GUID (`VirtualDirectoryIdParameter` takes it; the control panel identifies the rows by it).
fn guid(ctx: &Ctx<'_>, key: &str) -> String {
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, format!("vdir\\{key}\\{}", ctx.env.hostname).to_lowercase().as_bytes()).to_string()
}

fn check_server(ctx: &Ctx<'_>, b: &Bound) -> Result<(), Error> {
    if let Some(s) = b.str("Server")
        && !super::server::matches_server(ctx, s)
    {
        return Err(Error::new(format!(
            "Exchange server \"{s}\" was not found. Please make sure you typed the name correctly."
        )));
    }
    Ok(())
}

const URL_PARAMS: [(&str, VdirSide); 2] = [("InternalUrl", VdirSide::Internal), ("ExternalUrl", VdirSide::External)];

/// The URL parameters that were given: `None` is `$null`.
pub(super) fn url_changes(b: &Bound) -> Result<Vec<(VdirSide, Option<Url>)>, Error> {
    let mut changes = Vec::new();
    for (param, side) in URL_PARAMS {
        if !b.has(param) {
            continue;
        }
        let url = match b.str(param) {
            None => None,
            Some(text) => Some(ex_store::parse_vdir_url(text).ok_or_else(|| {
                Error::new(format!("The property value you specified, \"{text}\" is invalid. Please check the value and provide a valid URL Absolute.")).with_param(param)
            })?),
        };
        changes.push((side, url));
    }
    Ok(changes)
}

pub(super) async fn store_urls(ctx: &Ctx<'_>, key: &str, changes: &[(VdirSide, Option<Url>)]) -> Result<(), Error> {
    for (side, url) in changes {
        ctx.store.set_vdir_url(key, *side, url.as_ref().map(Url::as_str)).await?;
    }
    Ok(())
}

/// `InternalUrl` and `ExternalUrl` of an object.
pub(super) fn url_cells(ctx: &Ctx<'_>, o: Obj, urls: &VdirUrls, key: &str) -> Obj {
    URL_PARAMS.iter().fold(o, |o, (name, side)| o.with(name, urls.url(key, *side, &ctx.env.hostname).map_or(Cell::Empty, Cell::text)))
}

/// A changed URL whose scheme,
/// host or port differs from the other web application's gives the warning.
pub(super) async fn warn_web_app_urls(ctx: &mut Ctx<'_>, key: &str, other: &str, changes: &[(VdirSide, Option<Url>)], warning: &str) -> Result<(), Error> {
    let urls = ctx.store.vdir_urls().await?;
    let current = |key: &str, side| urls.url(key, side, &ctx.env.hostname).and_then(|u| ex_store::parse_vdir_url(&u));
    // only a value that changes counts (`IsModified`)
    let differs = changes.iter().filter(|(side, url)| *url != current(key, *side)).any(|(side, url)| {
        let theirs = current(other, *side);
        match (url, &theirs) {
            (Some(a), Some(b)) => (a.scheme(), a.host_str(), a.port_or_known_default()) != (b.scheme(), b.host_str(), b.port_or_known_default()),
            (a, b) => a.is_some() != b.is_some(),
        }
    });
    if differs {
        ctx.warn(warning);
    }
    Ok(())
}

async fn mapi_urls(ctx: &Ctx<'_>, changes: Vec<(VdirSide, Option<Url>)>) -> Result<Vec<(VdirSide, Option<Url>)>, Error> {
    let urls = ctx.store.vdir_urls().await?;
    let after: Vec<Option<Url>> = URL_PARAMS
        .iter()
        .map(|(_, side)| match changes.iter().find(|c| c.0 == *side) {
            Some((_, url)) => url.clone(),
            None => urls.url("mapi", *side, &ctx.env.hostname).and_then(|u| ex_store::parse_vdir_url(&u)),
        })
        .collect();
    if after.iter().flatten().any(|u| u.scheme() != "https") {
        return Err(Error::new("The ExternalUrl and InternalUrl parameters must use HTTPS."));
    }
    if after.iter().all(Option::is_none) {
        return Err(Error::new("To configure the MAPI/HTTP feature you must specify the InternalUrl, ExternalUrl, or both."));
    }
    Ok(changes
        .into_iter()
        .map(|(side, url)| (side, url.and_then(|u| ex_store::parse_vdir_url(&format!("https://{}/mapi", u.host_str().unwrap_or_default())))))
        .collect())
}

/// Without -Force a changed URL whose host does not resolve
/// is confirmed first (`NewWebServicesVirtualDirectory.IsValidHost`); a shell without a console cannot ask.
async fn check_hosts(changes: &[(VdirSide, Option<Url>)]) -> Result<(), Error> {
    for (name, side) in URL_PARAMS {
        let Some(url) = changes.iter().find(|c| c.0 == side).and_then(|c| c.1.as_ref()) else { continue };
        let host = url.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']');
        let resolves = !host.is_empty() && tokio::net::lookup_host((host, 0)).await.is_ok_and(|mut a| a.next().is_some());
        if !resolves {
            return Err(Error::new(format!(
                "{PROMPT_FAILED}The host specified for the \"{name}\" parameter can't be resolved. Are you sure you want to continue?"
            )));
        }
    }
    Ok(())
}

/// PowerShell's text when a cmdlet asks and the host cannot; the control panel shows the question instead.
pub const PROMPT_FAILED: &str = "A command that prompts the user failed because the host program or the command type does not support user interaction. The host was attempting to request confirmation with the following message: ";

async fn object(ctx: &Ctx<'_>, key: &str) -> Result<Obj, Error> {
    let oauth = ctx.store.vdir_oauth_enabled(key).await?;
    let dc: Vec<String> = ctx.env.default_domain().split('.').map(|l| format!("DC={l}")).collect();
    let name = name_of(key);
    let mut o = Obj::new().with("Name", Cell::text(name)).with("Server", Cell::text(server(ctx)));
    if key == "mapi" {
        let m = match ctx.store.mapi_iis_methods().await? {
            Some(m) => m,
            None => MAPI_DEFAULT_IIS_METHODS.iter().map(|s| (*s).to_owned()).collect(),
        };
        o = o.with("IISAuthenticationMethods", Cell::multi(m));
    } else if key != "ecp" {
        o = o.with("OAuthAuthentication", Cell::Bool(oauth));
    }
    if key != "autodiscover" {
        o = url_cells(ctx, o, &ctx.store.vdir_urls().await?, key);
    }
    // What the HTTP front end offers there (`AppState::challenge_values`): Basic everywhere, Windows authentication on all
    // but ActiveSync, never Digest.
    if matches!(key, "ews" | "autodiscover") {
        o = o.with("BasicAuthentication", Cell::Bool(true)).with("WindowsAuthentication", Cell::Bool(true)).with("DigestAuthentication", Cell::Bool(false));
        let mut methods = vec!["Basic".to_owned(), "Ntlm".to_owned(), "Negotiate".to_owned()];
        if oauth {
            methods.push("OAuth".to_owned());
        }
        o = o.with("InternalAuthenticationMethods", Cell::multi(methods));
    }
    if key == "activesync" {
        // the server listens with TLS only
        o = o.with("BasicAuthEnabled", Cell::Bool(true)).with("WebSiteSSLEnabled", Cell::Bool(true));
        let mode = ctx.store.vdir_client_cert_auth(key).await?.unwrap_or_else(|| "Ignore".into());
        o = o.with("ClientCertAuth", Cell::text(mode));
    }
    Ok(common_properties(ctx, o, key)
        .with("Identity", Cell::text(identity(ctx, key)))
        .with("IsValid", Cell::Bool(true))
        .with("ExchangeVersion", Cell::text("0.20 (15.0.0.0)"))
        .with("DistinguishedName", Cell::text(format!("CN={name},CN=HTTP,CN=Protocols,CN={},CN=Servers,CN=Exchange Administrative Group (FYDIBOHF23SPDLT),CN=Administrative Groups,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}", server(ctx), dc.join(","))))
        .with("ObjectState", Cell::text("Unchanged")))
}

/// What every virtual directory object carries (`ExchangeVirtualDirectory`): no display name, the server's version, a
/// GUID of its own. The server keeps no change time.
pub(super) fn common_properties(ctx: &Ctx<'_>, o: Obj, key: &str) -> Obj {
    let guid = guid(ctx, key);
    o.with("AdminDisplayName", Cell::Text(String::new()))
        .with("AdminDisplayVersion", Cell::text(super::servers::ADMIN_DISPLAY_VERSION))
        .with("WhenChanged", Cell::Empty)
        .with("Guid", Cell::text(guid))
}

/// `Get-PowerShellVirtualDirectory`: the server has no `/PowerShell` directory, so there is no object.
pub(crate) async fn get_powershell(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    check_server(ctx, &b)?;
    if let Some(ident) = b.str("Identity") {
        return Err(not_found(ctx, ident));
    }
    Ok(Out::table(Vec::new(), VIEW))
}

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!(
        "The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.",
        ctx.env.hostname
    ))
}

pub(crate) async fn get(ctx: &mut Ctx<'_>, b: Bound, key: &'static str) -> Result<Out, Error> {
    check_server(ctx, &b)?;
    if let Some(ident) = b.str("Identity")
        && !matches(ctx, key, ident)
    {
        return Err(not_found(ctx, ident));
    }
    Ok(Out::table(vec![object(ctx, key).await?], VIEW))
}

pub(crate) async fn set(ctx: &mut Ctx<'_>, b: Bound, key: &'static str) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default();
    if !matches(ctx, key, ident) {
        return Err(not_found(ctx, ident));
    }
    let mut changes = url_changes(&b)?;
    if key == "mapi" {
        changes = mapi_urls(ctx, changes).await?;
    } else if key == "ews" && !b.switch("Force") {
        check_hosts(&changes).await?;
    } else if key == "ecp" {
        warn_web_app_urls(ctx, "ecp", "owa", &changes, "You've changed the InternalURL or ExternalURL of the ECP virtual directory. Please make the same change to the OWA virtual directory in the same website.").await?;
    }
    if key == "mapi" {
        if b.has("IISAuthenticationMethods") {
            let mut methods = Vec::new();
            for m in b.list("IISAuthenticationMethods") {
                let Some(canon) = AUTH_METHOD.names.iter().find(|n| n.eq_ignore_ascii_case(m.trim())) else {
                    return Err(Error::new(format!(
                        "Cannot process argument transformation on parameter 'IISAuthenticationMethods'. Cannot convert value \"{m}\" to type \"Microsoft.Exchange.Data.Directory.SystemConfiguration.AuthenticationMethod\". Error: \"Unable to match the identifier name {m} to a valid enumerator name. Specify one of the following enumerator names and try again: {}\"",
                        AUTH_METHOD.names.join(", ")
                    )));
                };
                if !methods.iter().any(|x: &String| x == canon) {
                    methods.push((*canon).to_owned());
                }
            }
            ctx.store.set_mapi_iis_methods(&methods).await?;
        }
    } else if let Some(v) = b.bool("OAuthAuthentication") {
        ctx.store.set_vdir_oauth(key, v).await?;
    }
    store_urls(ctx, key, &changes).await?;
    Ok(Out::none())
}

/// `Set-ActiveSyncVirtualDirectory`. The other parameters are not modelled.
pub(crate) async fn set_activesync(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default();
    if !matches(ctx, "activesync", ident) {
        return Err(not_found(ctx, ident));
    }
    let changes = url_changes(&b)?;
    if let Some(v) = b.str("ClientCertAuth") {
        let Some(m) = ex_http_mode(v) else {
            return Err(Error::new(
                "The value that you entered for ClientCertAuth isn't valid. Valid values are: Ignore, Accepted, and Required.",
            ));
        };
        ctx.store.set_vdir_client_cert_auth("activesync", m).await?;
    }
    store_urls(ctx, "activesync", &changes).await?;
    Ok(Out::none())
}

fn ex_http_mode(v: &str) -> Option<&'static str> {
    ["Ignore", "Accepted", "Required"].into_iter().find(|m| m.eq_ignore_ascii_case(v.trim()))
}

pub(crate) async fn get_activesync(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    get(ctx, b, "activesync").await
}
