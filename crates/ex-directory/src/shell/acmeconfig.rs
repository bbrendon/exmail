//! `Get-AcmeConfig`, `Set-AcmeConfig`: the settings of the certificate that the server requests and renews by itself (ACME,
//! RFC 8555: Let's Encrypt and others).
//!
//! Exchange has no ACME. The cmdlets, their parameters and their properties are our own, modelled on `Get-AuthConfig` and
//! `Set-AuthConfig`: one object with the settings of the server. See `docs/acme.md`.

use super::args::Bound;
use super::certificate::{AcmeState, damaged, host, settings, shown, utc};
use super::common::apply_multi;
use super::fmt::{Cell, Obj};
use super::remotedomain::time;
use super::{Ctx, Error, Out};
use ex_store::acme::{AcmeConfig, LETS_ENCRYPT, check_directory_url, check_email, check_name, normal_name, normal_url, same_terms};
use std::net::SocketAddr;

/// Let's Encrypt takes 100 names in a certificate.
const MAX_NAMES: usize = 100;

/// The state in one word, when something is to be done next, and the explanation.
fn status(c: &AcmeConfig, tls: bool, usable: &Result<(), String>, s: Option<&AcmeState>) -> (&'static str, Option<i64>, String) {
    if !c.enabled {
        return ("Disabled", None, String::new());
    }
    if tls {
        return ("NotUsed", None, "[tls] in exmail.toml names the certificate of the server".into());
    }
    if let Err(e) = usable {
        return ("Invalid", None, e.clone());
    }
    let Some(s) = s else { return ("Unknown", None, String::new()) };
    if let Some(e) = &s.port_error {
        return ("PortUnavailable", None, shown(e));
    }
    if let Some(since) = s.requesting {
        return ("Requesting", None, format!("a certificate is being requested since {}", utc(since)));
    }
    if s.kept {
        return ("Pending", None, "the certificate that was kept from this directory is used again as soon as the server runs".into());
    }
    match (s.needed, &s.wait) {
        (None, _) => ("Valid", s.renewal, "NextAttempt is the time of the renewal at the latest".into()),
        (Some(why), Some(w)) => ("Waiting", Some(w.until), format!("{why}; {}", w.reason)),
        (Some(why), None) => ("Pending", None, format!("{why}; the server requests one as soon as it runs")),
    }
}

pub(crate) async fn get_config(ctx: &mut Ctx<'_>, _: Bound) -> Result<Out, Error> {
    let host = host(ctx)?;
    let c = settings(ctx).await?;
    let tls = host.tls_section();
    let usable = c.check(&ctx.env.hostname, &ctx.env.domains);
    let state = match host.acme_state(&c, chrono::Utc::now().timestamp()) {
        Ok(s) => Some(s),
        Err(e) => {
            ctx.warn(format!("The state of the automatic certificate isn't shown: {}", shown(&e)));
            None
        }
    };
    let s = state.as_ref();
    let expires = s.and_then(|s| s.expires);
    if c.enabled && tls {
        ctx.warn("The automatic certificate is enabled but not used, because [tls] in exmail.toml names the certificate of the server. Remove [tls] and restart exmail, or use Set-AcmeConfig -Enabled $false.");
    } else if c.enabled
        && let Err(e) = &usable
    {
        ctx.warn(format!("No certificate is requested: {e}"));
    } else if !c.enabled
        && !tls
        && let Some(end) = expires
    {
        ctx.warn(not_renewed(end));
    }
    let (status, next, details) = status(&c, tls, &usable, s);
    let list = |v: &[String]| if v.is_empty() { Cell::Empty } else { Cell::multi(v.iter().cloned()) };
    let error = s.and_then(|s| s.last_error.as_ref());
    let o = Obj::new()
        .with("Enabled", Cell::Bool(c.enabled))
        .with("AcceptTermsOfService", Cell::Bool(c.accept_terms))
        .with("ContactEmail", Cell::opt(c.contact_email.as_deref()))
        .with("DomainName", list(&c.domain_names))
        .with("DirectoryUrl", Cell::text(&c.directory_url))
        .with("HttpListen", Cell::text(c.http_listen.to_string()))
        .with("RootCertificates", list(&c.root_certificates.iter().map(|r| shown(&host.describe_root(r))).collect::<Vec<_>>()))
        .with("RequestedDomains", list(&c.names(&ctx.env.hostname, &ctx.env.domains)))
        .with("Status", Cell::text(status))
        .with("StatusDetails", Cell::text(details))
        .with("NextAttempt", next.map_or(Cell::Empty, |t| time(t, false)))
        .with("RequestPending", Cell::Bool(ctx.store.acme_request().await?.is_some()))
        .with("LastError", error.map_or(Cell::Empty, |(_, e)| Cell::text(shown(e))))
        .with("LastErrorTime", error.map_or(Cell::Empty, |(at, _)| time(*at, false)))
        .with("FailedAttempts", s.map_or(Cell::Empty, |s| Cell::Int(i64::from(s.failures))))
        .with("CertificateExpires", expires.map_or(Cell::Empty, |t| time(t, false)))
        .with("WhenChanged", if c.changed == 0 { Cell::Empty } else { time(c.changed, false) });
    Ok(Out::list(vec![o]))
}

fn not_renewed(end: i64) -> String {
    format!("The certificate that was requested automatically stays in use but is no longer renewed. It expires on {}.", utc(end))
}

/// The names of the certificate after `-DomainName`. Something added to or removed from the default names starts from these.
fn names(ctx: &Ctx<'_>, b: &Bound, c: &AcmeConfig) -> Result<Vec<String>, String> {
    let Some(m) = b.multi("DomainName") else { return Ok(Vec::new()) };
    let mut m = m.clone();
    for list in [Some(&mut m.add), Some(&mut m.remove), m.replace.as_mut()].into_iter().flatten() {
        *list = list.iter().map(|n| normal_name(n)).filter(|n| !n.is_empty()).collect();
    }
    let to_default = m.replace.as_ref().is_some_and(Vec::is_empty) && m.add.is_empty();
    let list = apply_multi(c.names(&ctx.env.hostname, &ctx.env.domains), &m);
    if list.is_empty() && !to_default {
        return Err("This would leave no name for the certificate. Use -DomainName $null to return to the default names.".into());
    }
    if list.len() > MAX_NAMES {
        return Err(format!("A certificate can have {MAX_NAMES} names at most."));
    }
    list.iter().try_for_each(|n| check_name(n))?;
    Ok(AcmeConfig { domain_names: list, ..AcmeConfig::default() }.names("", &[]).into_iter().filter(|n| !n.is_empty()).collect())
}

pub(crate) async fn set_config(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let host = host(ctx)?;
    let tls = host.tls_section();
    // `$null` and an empty text return a setting to its default.
    let text = |param: &str| b.has(param).then(|| b.str(param).map(str::trim).filter(|v| !v.is_empty()));
    let email = text("ContactEmail");
    if let Some(Some(e)) = email {
        check_email(e).map_err(|e| Error::new(e).with_param("ContactEmail"))?;
    }
    let url = text("DirectoryUrl").map(|u| u.unwrap_or(LETS_ENCRYPT));
    if let Some(u) = url {
        check_directory_url(u).map_err(|e| Error::new(e).with_param("DirectoryUrl"))?;
    }
    let url = url.map(normal_url);
    let listen = match text("HttpListen") {
        None => None,
        Some(None) => Some(AcmeConfig::default().http_listen),
        Some(Some(a)) => Some(a.parse::<SocketAddr>().ok().filter(|a| a.port() != 0).ok_or_else(|| {
            Error::new(format!("{a:?} isn't an address to listen on. Give an IP address and a port, for example 0.0.0.0:80, or [::]:80 for IPv4 and IPv6.")).with_param("HttpListen")
        })?),
    };
    let roots = match text("RootCertificateFile") {
        None => None,
        Some(None) => Some(Vec::new()),
        Some(Some(f)) => Some(host.read_roots(f).map_err(|e| Error::new(shown(&e)).with_param("RootCertificateFile"))?),
    };
    if b.bool("Enabled") == Some(true) && tls {
        return Err(Error::new("The automatic certificate can't be enabled, because [tls] in exmail.toml names the certificate of the server. Remove [tls] and restart exmail first.").with_param("Enabled"));
    }
    let refused = ex_store::Error::Refused;
    let (before, after, replaced) = ctx
        .store
        .change_acme_config(b.switch("Force"), |c| {
            if b.has("DomainName") {
                c.domain_names = names(ctx, &b, c).map_err(refused)?;
            }
            if let Some(e) = email {
                c.contact_email = e.map(str::to_owned);
            }
            if let Some(u) = url {
                if c.accept_terms && b.bool("AcceptTermsOfService").is_none() && !same_terms(&c.directory_url, &u) {
                    return Err(refused("The terms of service that were accepted are those of another certificate authority. Read the ones of the new authority, and then use -AcceptTermsOfService $true in the same command.".into()));
                }
                c.directory_url = u;
            }
            if let Some(l) = listen {
                c.http_listen = l;
            }
            if let Some(r) = roots {
                c.root_certificates = r;
            }
            if let Some(v) = b.bool("AcceptTermsOfService") {
                c.accept_terms = v;
            }
            if let Some(v) = b.bool("Enabled") {
                c.enabled = v;
            }
            // What is enabled can always be used, so a server never starts on settings that it cannot follow.
            if c.enabled { c.check(&ctx.env.hostname, &ctx.env.domains).map_err(refused) } else { Ok(()) }
        })
        .await
        .map_err(damaged)?;
    if replaced {
        ctx.warn("The stored settings were damaged and are replaced. Everything that isn't given in this command has the value of the defaults.");
    } else if before == after {
        ctx.warn("The command completed successfully but no settings of the automatic certificate have been modified.");
        return Ok(Out::none());
    }
    if after.enabled && tls {
        ctx.warn("The settings are stored but not used, because [tls] in exmail.toml names the certificate of the server.");
    } else if after.enabled {
        ctx.warn(format!(
            "A running server takes up the change within seconds. The certificate is for {}, from {}. Get-AcmeConfig shows the state.",
            after.names(&ctx.env.hostname, &ctx.env.domains).join(", "),
            after.directory_url
        ));
    } else if before.enabled && !tls {
        // Nothing to say when it is not known; Get-AcmeConfig tells why.
        if let Some(end) = host.acme_state(&after, chrono::Utc::now().timestamp()).ok().and_then(|s| s.expires) {
            ctx.warn(not_renewed(end));
        }
    }
    if !tls
        && (after.directory_url != before.directory_url || (after.enabled && !before.enabled))
        && let Ok(s) = host.acme_state(&after, chrono::Utc::now().timestamp())
        && (s.other_directory.is_some() || s.unknown_directory)
        && let Some(end) = s.expires
    {
        let new = &after.directory_url;
        let when = if after.enabled { "" } else { ", once the automatic certificate is enabled" };
        ctx.warn(match s.other_directory.as_deref().map(shown) {
            Some(other) if s.kept => {
                format!("The certificate that was kept from {new} is used again without a request{when}. The one in use, which comes from {other}, is kept in turn.")
            }
            Some(other) => format!(
                "The certificate in use comes from {other} and is valid until {}. One from {new} takes its place as soon as it is issued{when}; clients don't trust the certificates of a staging directory. The one in use is kept, and used again without a request when -DirectoryUrl leads back to {other}.",
                utc(end)
            ),
            None => format!(
                "It isn't recorded where the certificate in use comes from, which is valid until {}. One from {new} takes its place{when}; clients don't trust the certificates of a staging directory. The one in use is kept as certificate-unknown.pem in the directory 'acme' of the data directory, but not used again by itself.",
                utc(end)
            ),
        });
    }
    Ok(Out::none())
}
