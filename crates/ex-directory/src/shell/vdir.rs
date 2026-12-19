//! `Get-`/`Set-` `AutodiscoverVirtualDirectory`, `WebServicesVirtualDirectory`, `OabVirtualDirectory` and
//! `MapiVirtualDirectory`: the OAuth setting of the directory, which the HTTP front end acts on (see
//! `ex_http::oauth`). `Get-ActiveSyncVirtualDirectory` shows the one directory the server has; Exchange's
//! `Set-ActiveSyncVirtualDirectory` has no OAuth parameter (the module stays on), so it is not provided.
//!
//!
//! Differences: there is no IIS, so only the OAuth module is switched; the other methods of `IISAuthenticationMethods`
//! are stored and shown but the server's Windows and Basic offers do not follow them. `Set-MapiVirtualDirectory` does
//! not require an internal or external URL (the server keeps none). There are no Back End directories.

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out};
use ex_store::MAPI_DEFAULT_IIS_METHODS;

/// The virtual directories: store key and IIS name.
const VDIRS: &[(&str, &str)] = &[
    ("autodiscover", "Autodiscover (Default Web Site)"),
    ("ews", "EWS (Default Web Site)"),
    ("oab", "OAB (Default Web Site)"),
    ("mapi", "mapi (Default Web Site)"),
    ("activesync", "Microsoft-Server-ActiveSync (Default Web Site)"),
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
    i.eq_ignore_ascii_case(name_of(key)) || i.eq_ignore_ascii_case(&identity(ctx, key))
}

fn check_server(ctx: &Ctx<'_>, b: &Bound) -> Result<(), Error> {
    if let Some(s) = b.str("Server") {
        let host = ctx.env.hostname.as_str();
        let short = host.split('.').next().unwrap_or(host);
        if !s.eq_ignore_ascii_case(host) && !s.eq_ignore_ascii_case(short) {
            return Err(Error::new(format!(
                "Exchange server \"{s}\" was not found. Please make sure you typed the name correctly."
            )));
        }
    }
    Ok(())
}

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
    } else {
        o = o.with("OAuthAuthentication", Cell::Bool(oauth));
    }
    Ok(o
        .with("Identity", Cell::text(identity(ctx, key)))
        .with("IsValid", Cell::Bool(true))
        .with("ExchangeVersion", Cell::text("0.20 (15.0.0.0)"))
        .with("DistinguishedName", Cell::text(format!("CN={name},CN=HTTP,CN=Protocols,CN={},CN=Servers,CN=Exchange Administrative Group (FYDIBOHF23SPDLT),CN=Administrative Groups,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}", server(ctx), dc.join(","))))
        .with("ObjectState", Cell::text("Unchanged")))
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
    Ok(Out::none())
}

pub(crate) async fn get_activesync(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    get(ctx, b, "activesync").await
}
