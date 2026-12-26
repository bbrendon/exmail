//! `Get-OwaVirtualDirectory` and `Set-OwaVirtualDirectory`, limited to what this server backs: the authentication
//! methods `AdfsAuthentication`, `FormsAuthentication`, `BasicAuthentication`, `WindowsAuthentication` and
//! `OAuthAuthentication`.
//!
//! This server has the one virtual directory `owa (Default Web Site)`; the flags are read by `ex-owa`.
//!
//! Differences: there is no ECP virtual directory, so `Set-OwaVirtualDirectory -AdfsAuthentication` does not require
//! `Set-EcpVirtualDirectory -AdfsAuthentication` first (`CannotConfigureAdfsOwaWithoutEcpFirst`); there is no IIS, so the
//! "restart IIS" warning is not shown. An authentication method that was never set shows the value the server acts on:
//! forms and basic `True`, windows `True`, adfs and oauth `False`.

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out};
use ex_store::OwaVdirAuth;

const VIEW: &[&str] = &["Name", "Server", "OwaVersion"];
const NAME: &str = "owa (Default Web Site)";

fn server(ctx: &Ctx<'_>) -> String {
    ctx.env
        .hostname
        .split('.')
        .next()
        .unwrap_or(&ctx.env.hostname)
        .to_ascii_uppercase()
}

fn identity(ctx: &Ctx<'_>) -> String {
    format!("{}\\{NAME}", server(ctx))
}

/// `ExchangeVirtualDirectory` identity: the name, or `SERVER\name`.
fn matches(ctx: &Ctx<'_>, ident: &str) -> bool {
    let i = ident.trim();
    i.eq_ignore_ascii_case(NAME) || i.eq_ignore_ascii_case(&identity(ctx)) || super::vdir::is_guid(ctx, "owa", i)
}

fn object(ctx: &Ctx<'_>, a: &OwaVdirAuth) -> Obj {
    let dc: Vec<String> = ctx
        .env
        .default_domain()
        .split('.')
        .map(|l| format!("DC={l}"))
        .collect();
    let o = Obj::new()
        .with("Name", Cell::text(NAME))
        .with("Server", Cell::text(server(ctx)))
        .with("OwaVersion", Cell::text("Exchange2013"))
        .with("BasicAuthentication", Cell::Bool(a.basic.unwrap_or(true)))
        .with("FormsAuthentication", Cell::Bool(a.forms.unwrap_or(true)))
        .with("WindowsAuthentication", Cell::Bool(a.windows.unwrap_or(true)))
        .with("AdfsAuthentication", Cell::Bool(a.adfs.unwrap_or(false)))
        .with("OAuthAuthentication", Cell::Bool(a.oauth.unwrap_or(false)))
        .with("Identity", Cell::text(identity(ctx)))
        .with("IsValid", Cell::Bool(true))
        .with("ExchangeVersion", Cell::text("0.20 (15.0.0.0)"))
        .with("DistinguishedName", Cell::text(format!("CN={NAME},CN={},CN=Servers,CN=Exchange Administrative Group (FYDIBOHF23SPDLT),CN=Administrative Groups,CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}", server(ctx), dc.join(","))))
        .with("ObjectState", Cell::text("Unchanged"));
    let methods = [(a.basic.unwrap_or(true), "Basic"), (a.forms.unwrap_or(true), "Fba"), (a.windows.unwrap_or(true), "Ntlm"), (a.adfs.unwrap_or(false), "Adfs"), (a.oauth.unwrap_or(false), "OAuth")];
    let o = o.with("InternalAuthenticationMethods", Cell::multi(methods.iter().filter(|m| m.0).map(|m| m.1.to_owned()).collect::<Vec<_>>()));
    super::vdir::common_properties(ctx, o, "owa")
}

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!(
        "The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.",
        ctx.env.hostname
    ))
}

pub(crate) async fn get_owa_virtual_directory(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    if let Some(s) = b.str("Server")
        && !super::server::matches_server(ctx, s)
    {
        return Err(Error::new(format!(
            "Exchange server \"{s}\" was not found. Please make sure you typed the name correctly."
        )));
    }
    if let Some(ident) = b.str("Identity")
        && !matches(ctx, ident)
    {
        return Err(not_found(ctx, ident));
    }
    let a = ctx.store.owa_vdir_auth().await?;
    let urls = ctx.store.vdir_urls().await?;
    Ok(Out::table(vec![super::vdir::url_cells(ctx, object(ctx, &a), &urls, "owa")], VIEW))
}

pub(crate) async fn set_owa_virtual_directory(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default();
    if !matches(ctx, ident) {
        return Err(not_found(ctx, ident));
    }
    let changes = super::vdir::url_changes(&b)?;
    super::vdir::warn_web_app_urls(ctx, "owa", "ecp", &changes, "You've changed the InternalURL or ExternalURL for the OWA virtual directory. Please make the same change for the ECP virtual directory in the same website.").await?;
    let cur = ctx.store.owa_vdir_auth().await?;
    let mut new = cur;
    for (param, slot) in [
        ("FormsAuthentication", &mut new.forms),
        ("BasicAuthentication", &mut new.basic),
        ("WindowsAuthentication", &mut new.windows),
        ("AdfsAuthentication", &mut new.adfs),
        ("OAuthAuthentication", &mut new.oauth),
    ] {
        if let Some(v) = b.bool(param) {
            *slot = Some(v);
        }
    }
    // Enabling Windows authentication turns forms off.
    if b.bool("WindowsAuthentication") == Some(true) && cur.forms.unwrap_or(true) {
        new.forms = Some(false);
    }
    // ... and ADFS and OAuth exclude each other.
    let (cur_adfs, cur_oauth) = (cur.adfs.unwrap_or(false), cur.oauth.unwrap_or(false));
    let (set_adfs, set_oauth) = (b.bool("AdfsAuthentication"), b.bool("OAuthAuthentication"));
    if (set_adfs == Some(true) && cur_oauth)
        || (set_oauth == Some(true) && cur_adfs)
        || (set_adfs == Some(true) && set_oauth == Some(true))
    {
        return Err(Error::new(
            "You can't enable both OAuth and ADFS authentication together. Re-run command to ensure only one of them is being enabled.",
        ));
    }
    ctx.store.change_owa_vdir_auth(&cur, &new).await?;
    super::vdir::store_urls(ctx, "owa", &changes).await?;
    let on = |v: Option<bool>, d: bool| v.unwrap_or(d);
    if !on(new.basic, true)
        && !on(new.windows, true)
        && !on(new.forms, true)
        && !on(new.adfs, false)
        && !on(new.oauth, false)
    {
        let id = identity(ctx);
        ctx.warn(format!("No form of authentication has been specified for the '{id}' virtual directory. Use the Set-OwaVirtualDirectory cmdlet to specify the authentication method."));
    }
    Ok(Out::none())
}
