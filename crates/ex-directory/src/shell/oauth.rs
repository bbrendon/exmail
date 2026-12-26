//! `New/Get/Set/Remove-AuthServer`, `New/Get/Set/Remove-AuthenticationPolicy`, `Get/Set-OrganizationConfig`.
//!
//!
//! `Get/Set-OrganizationConfig` model `OAuth2ClientProfileEnabled`, `DefaultAuthenticationPolicy`, the AD FS sign-in
//! settings (`AdfsIssuer`, `AdfsAudienceUris`, `AdfsSignCertificateThumbprints`, `AdfsEncryptCertificateThumbprint`;
//! `ADOrganizationConfig`, `AdfsAuthenticationConfig`) and `ActivityBasedAuthenticationTimeoutInterval` / `...Enabled`.
//! The cmdlet parameter is `...TimeoutEnabled`: `...TimeoutDisabled` is only the schema bit behind it. The other
//! properties of the organization object are not modelled.

use super::args::Bound;
use super::common::apply_multi;
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out};
use crate::oauth::http::FetchOptions;
use crate::oauth::metadata::{self, MetadataError, is_guid};
use ex_store::{AUTH_POLICY_PROTOCOLS, AuthPolicyRec, AuthServerRec};

// The fixed container of the objects, for the `already exists` text.
fn dn(ctx: &Ctx<'_>, name: &str, container: &str) -> String {
    let dc: Vec<String> = ctx
        .env
        .default_domain()
        .split('.')
        .map(|l| format!("DC={l}"))
        .collect();
    format!(
        "CN={name},CN={container},CN=First Organization,CN=Microsoft Exchange,CN=Services,CN=Configuration,{}",
        dc.join(",")
    )
}

fn exists(ctx: &Ctx<'_>, name: &str, container: &str) -> Error {
    Error::new(format!(
        "Active Directory operation failed on {}. The object '{}' already exists.",
        ctx.env.hostname,
        dn(ctx, name, container)
    ))
}

fn not_found(ctx: &Ctx<'_>, ident: &str) -> Error {
    Error::new(format!(
        "The operation couldn't be performed because object '{ident}' couldn't be found on '{}'.",
        ctx.env.hostname
    ))
}

const SERVERS: &str = "Auth Servers,CN=Auth Configuration";

// ---------------------------------------------------------------- Auth servers

/// `AuthServerType` names (`New-AuthServer -Type`).
pub static AUTH_SERVER_TYPE: super::args::EnumDef = super::args::EnumDef {
    ty: "Microsoft.Exchange.Data.Directory.SystemConfiguration.AuthServerType",
    names: &[
        "Unknown",
        "MicrosoftACS",
        "Facebook",
        "LinkedIn",
        "ADFS",
        "AzureAD",
        "SandboxFacebook",
        "SandboxLinkedIn",
        "SandboxGoogle",
        "SandboxSinaWeibo",
        "SandboxTwitter",
        "SandboxYahoo",
        "OutlookMobileGoogle",
        "GoogleIdToken",
        "OwaUserVoice",
        "WebClientGoogle",
        "SubstrateSts",
        "SandboxFlickr",
        "SandboxPickit",
        "MicrosoftAgendaGoogle",
    ],
};

const VIEW_SERVER: &[&str] = &[
    "Name",
    "IssuerIdentifier",
    "Realm",
    "TokenIssuingEndpoint",
    "Enabled",
];

fn server_obj(s: &AuthServerRec) -> Obj {
    Obj::new()
        .with("Name", Cell::text(&s.name))
        .with("IssuerIdentifier", Cell::text(&s.issuer_identifier))
        .with(
            "TokenIssuingEndpoint",
            Cell::text(&s.token_issuing_endpoint),
        )
        .with(
            "AuthorizationEndpoint",
            Cell::text(&s.authorization_endpoint),
        )
        .with(
            "ApplicationIdentifier",
            Cell::text(&s.application_identifier),
        )
        .with("AuthMetadataUrl", Cell::text(&s.auth_metadata_url))
        .with("DomainName", Cell::multi(s.domain_names.iter().cloned()))
        .with("Realm", Cell::text(&s.realm))
        .with("Type", Cell::text(&s.ty))
        .with("Enabled", Cell::Bool(s.enabled))
        .with(
            "IsDefaultAuthorizationEndpoint",
            Cell::Bool(s.is_default_authorization_endpoint),
        )
        .with("GraphBaseUrl", Cell::text(&s.graph_base_url))
        .with("Identity", Cell::text(&s.name))
}

/// Types `New-AuthServer` creates from a metadata document.
fn is_metadata_type(t: &str) -> bool {
    matches!(
        t,
        "ADFS" | "AzureAD" | "GoogleIdToken" | "SubstrateSts" | "MicrosoftACS"
    )
}

/// Types `New-AuthServer -AppSecret` creates (`NewAuthServer.InternalValidate`).
fn is_app_secret_type(t: &str) -> bool {
    matches!(
        t,
        "Facebook"
            | "LinkedIn"
            | "SandboxFacebook"
            | "SandboxLinkedIn"
            | "SandboxGoogle"
            | "SandboxSinaWeibo"
            | "SandboxTwitter"
            | "SandboxYahoo"
            | "OutlookMobileGoogle"
            | "OwaUserVoice"
            | "WebClientGoogle"
    )
}

/// `OAuthTaskHelper.FixAuthMetadataUrl`: an AD FS URL without a path is the federation metadata document.
fn fix_metadata_url(s: &mut AuthServerRec) {
    if s.ty == "ADFS"
        && let Ok(u) = s.auth_metadata_url.parse::<hyper::Uri>()
        && matches!(u.scheme_str(), Some("http" | "https"))
        && u.path() == "/"
        && let (Some(sch), Some(auth)) = (u.scheme_str(), u.authority())
    {
        s.auth_metadata_url =
            format!("{sch}://{auth}/federationmetadata/2007-06/federationmetadata.xml");
    }
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// `OAuthTaskHelper.FetchAuthMetadata`.
async fn fetch_metadata(
    ctx: &mut Ctx<'_>,
    s: &mut AuthServerRec,
    trust: bool,
    update_id_realm: bool,
) -> Result<(), Error> {
    let url = s.auth_metadata_url.clone();
    let valid = url
        .parse::<hyper::Uri>()
        .ok()
        .filter(|u| matches!(u.scheme_str(), Some("http" | "https")) && u.authority().is_some());
    let Some(uri) = valid else {
        return Err(Error::new(format!(
            "The specified metadata url '{url}' is invalid."
        )));
    };
    if uri.scheme_str() != Some("https") {
        ctx.warn(format!(
            "The specified AuthMetadataUrl \"{url}\" is not over the recommended secure https channel. Make sure the contents of this metadata document are as expected by checking the properties of this configuration."
        ));
    }
    let opts = FetchOptions {
        trust_any_cert: trust,
        ..Default::default()
    };
    let mut m = metadata::acquire(&url, true, &opts)
        .await
        .map_err(|e| match e {
            MetadataError::Client(t) | MetadataError::Parser(t) => Error::new(t),
        })?;
    metadata::set_endpoints_if_wsfed(&mut m, &s.ty, &url);
    let realm = m.realm.clone().unwrap_or_default();
    if update_id_realm {
        s.issuer_identifier = m.service_name.clone();
        s.realm = realm;
    } else if !same(&s.issuer_identifier, &m.service_name) || !same(&s.realm, &realm) {
        return Err(Error::new(format!(
            "The Auth Metadata document contains the Identifier '{}' and Realm '{realm}' information. One or more of these are different from the ones that are currently configured. The current configured ones are '{}' as Identifier and '{}' as Realm. If this is intentional, delete the current configuration and re-create the configuration with the new Auth Metadata document.",
            m.service_name, s.issuer_identifier, s.realm
        )));
    }
    if m.certificates.len() > 10 {
        return Err(Error::new("Too many certificates were specified."));
    }
    s.certificates = m.certificates;
    s.rsa_keys = m.rsa_keys;
    if let Some(t) = m.issuing_endpoint {
        s.token_issuing_endpoint = t;
    }
    if let Some(a) = m.authorization_endpoint {
        s.authorization_endpoint = a;
    }
    Ok(())
}

/// `OAuthTaskHelper.ValidateAuthServerRealmAndUniqueness`. `idx` is the position of `s` in `all` (None: new).
fn validate_realm_and_uniqueness(
    all: &[AuthServerRec],
    idx: Option<usize>,
    s: &AuthServerRec,
) -> Result<(), Error> {
    // Without multi-tenancy the realm of ACS and Azure AD servers is the tenant GUID.
    if matches!(s.ty.as_str(), "MicrosoftACS" | "AzureAD")
        && (s.realm.is_empty() || !is_guid(&s.realm))
    {
        return Err(Error::new(format!(
            "The specified realm \"{}\" for this AuthServer is invalid. Realm must be a Guid.",
            s.realm
        )));
    }
    let others = || {
        all.iter()
            .enumerate()
            .filter(move |(i, _)| Some(*i) != idx)
            .map(|(_, o)| o)
    };
    if let Some(o) = others().find(|o| {
        same(&o.issuer_identifier, &s.issuer_identifier) && o.ty == s.ty && same(&o.realm, &s.realm)
    }) {
        return Err(Error::new(format!(
            "Found existing Auth Server \"{}\" with duplicate properties.",
            o.name
        )));
    }
    if matches!(s.ty.as_str(), "MicrosoftACS" | "AzureAD" | "SubstrateSts")
        && let Some(o) = others().find(|o| o.ty == s.ty && same(&o.realm, &s.realm))
    {
        return Err(Error::new(if s.realm.is_empty() {
            format!(
                "Found existing Auth Server \"{}\" with empty realm.",
                o.name
            )
        } else {
            format!(
                "Found existing Auth Server \"{}\" with the realm \"{}\".",
                o.name, s.realm
            )
        }));
    }
    Ok(())
}

/// `OAuthTaskHelper.ValidateAuthServerAuthorizationEndpoint`.
fn validate_default_endpoint(
    ctx: &mut Ctx<'_>,
    all: &[AuthServerRec],
    idx: Option<usize>,
    s: &AuthServerRec,
) -> Result<(), Error> {
    let others = || {
        all.iter()
            .enumerate()
            .filter(move |(i, _)| Some(*i) != idx)
            .map(|(_, o)| o)
    };
    let default_type = |o: &AuthServerRec| matches!(o.ty.as_str(), "ADFS" | "AzureAD");
    if s.is_default_authorization_endpoint {
        if let Some(o) = others().find(|o| default_type(o) && o.is_default_authorization_endpoint) {
            return Err(Error::new(format!(
                "An Auth Server '{}' with a default authorization endpoint already exists.",
                o.name
            )));
        }
    } else if !others().any(|o| default_type(o) && o.is_default_authorization_endpoint) {
        ctx.warn("None of the Auth Servers have the default authorization endpoint property set.");
    }
    Ok(())
}

fn domain_names(items: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for i in items {
        let d = i.trim().to_ascii_lowercase();
        if !d.is_empty() && !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

pub(crate) async fn new_auth_server(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = b.str("Name").unwrap_or_default().to_owned();
    let mut all = ctx.store.edit_auth_servers().await?;
    if all.iter().any(|s| same(&s.name, &name)) {
        return Err(exists(ctx, &name, SERVERS));
    }
    let mut s = AuthServerRec {
        name,
        enabled: b.bool("Enabled").unwrap_or(true),
        application_identifier: b
            .str("ApplicationIdentifier")
            .unwrap_or_default()
            .to_owned(),
        graph_base_url: b.str("GraphBaseUrl").unwrap_or_default().to_owned(),
        created: chrono::Utc::now().timestamp(),
        ..Default::default()
    };
    if b.has("DomainName") {
        s.domain_names = domain_names(b.list("DomainName"));
    }
    if b.has("AppSecret") {
        // AppSecretParameterSet: the consumer-service types. The secret is only used for token requests to the
        // service, which this server never makes, so it is not kept.
        s.ty = b.str("Type").unwrap_or("Unknown").to_owned();
        if !is_app_secret_type(&s.ty) {
            return Err(Error::new(
                "The specified type for the Auth Server is invalid.",
            ));
        }
        s.issuer_identifier = b.str("IssuerIdentifier").unwrap_or_default().to_owned();
        s.token_issuing_endpoint = b.str("TokenIssuingEndpoint").unwrap_or_default().to_owned();
        s.authorization_endpoint = b
            .str("AuthorizationEndpoint")
            .unwrap_or_default()
            .to_owned();
    } else {
        s.ty = b.str("Type").unwrap_or("MicrosoftACS").to_owned();
        if !is_metadata_type(&s.ty) {
            return Err(Error::new(
                "The specified type for the Auth Server is invalid.",
            ));
        }
        s.auth_metadata_url = b.str("AuthMetadataUrl").unwrap_or_default().to_owned();
        fix_metadata_url(&mut s);
        fetch_metadata(ctx, &mut s, b.switch("TrustAnySSLCertificate"), true).await?;
        validate_realm_and_uniqueness(&all, None, &s)?;
    }
    all.push(s.clone());
    ctx.store.save_auth_servers(&all).await?;
    Ok(Out::table(vec![server_obj(&s)], VIEW_SERVER))
}

pub(crate) async fn get_auth_server(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let all = ctx.store.auth_servers().await?;
    let mut out: Vec<&AuthServerRec> = match b.str("Identity") {
        Some(i) => {
            let f: Vec<&AuthServerRec> = all.iter().filter(|s| same(&s.name, i)).collect();
            if f.is_empty() {
                return Err(not_found(ctx, i));
            }
            f
        }
        None => all.iter().collect(),
    };
    out.sort_by_key(|s| s.name.to_ascii_lowercase());
    Ok(Out::table(
        out.into_iter().map(server_obj).collect(),
        VIEW_SERVER,
    ))
}

pub(crate) async fn set_auth_server(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = ctx.store.edit_auth_servers().await?;
    let Some(idx) = all.iter().position(|s| same(&s.name, &ident)) else {
        return Err(not_found(ctx, &ident));
    };
    let mut s = all[idx].clone();
    // `SetAuthServer.PrepareDataObject` (the decompilation of this method is damaged; the rules are read from the
    // parameter sets): metadata parameters only apply to servers that use a metadata document, the secret
    // parameters only to servers that do not.
    let metadata_given = b.has("AuthMetadataUrl") || b.switch("RefreshAuthMetadata");
    let secret_given = ["AppSecret", "IssuerIdentifier", "TokenIssuingEndpoint"]
        .iter()
        .any(|n| b.has(n));
    if (metadata_given && is_app_secret_type(&s.ty)) || (secret_given && is_metadata_type(&s.ty)) {
        return Err(Error::new(
            "The specified properties do not apply to this Auth Server configuration.",
        ));
    }
    if let Some(v) = b.str("IssuerIdentifier") {
        s.issuer_identifier = v.to_owned();
    }
    if let Some(v) = b.str("TokenIssuingEndpoint") {
        s.token_issuing_endpoint = v.to_owned();
    }
    if let Some(v) = b.str("ApplicationIdentifier") {
        s.application_identifier = v.to_owned();
    }
    if let Some(v) = b.str("GraphBaseUrl") {
        s.graph_base_url = v.to_owned();
    }
    if let Some(v) = b.bool("Enabled") {
        s.enabled = v;
    }
    if let Some(mv) = b.multi("DomainName") {
        s.domain_names = domain_names(apply_multi(s.domain_names.clone(), mv));
    }
    let trust = b.switch("TrustAnySSLCertificate");
    if let Some(u) = b.str("AuthMetadataUrl") {
        s.auth_metadata_url = u.to_owned();
        fix_metadata_url(&mut s);
        fetch_metadata(ctx, &mut s, trust, false).await?;
        validate_realm_and_uniqueness(&all, Some(idx), &s)?;
    } else if b.switch("RefreshAuthMetadata") {
        fetch_metadata(ctx, &mut s, trust, false).await?;
    }
    if let Some(v) = b.bool("IsDefaultAuthorizationEndpoint") {
        s.is_default_authorization_endpoint = v;
        validate_default_endpoint(ctx, &all, Some(idx), &s)?;
    }
    all[idx] = s;
    super::common::mark_replaced(&b, &mut all, &[("DomainName", format!("/{idx}/domain_names"))]);
    ctx.store.save_auth_servers(&all).await?;
    Ok(Out::none())
}

pub(crate) async fn remove_auth_server(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = ctx.store.edit_auth_servers().await?;
    let Some(pos) = all.iter().position(|s| same(&s.name, &ident)) else {
        return Err(not_found(ctx, &ident));
    };
    all.remove(pos);
    ctx.store.save_auth_servers(&all).await?;
    Ok(Out::none())
}

// ---------------------------------------------------------------- Authentication policies

const POLICIES: &str = "Auth Policies";

fn policy_obj(p: &AuthPolicyRec) -> Obj {
    let mut o = Obj::new()
        .with("Name", Cell::text(&p.name))
        .with("Identity", Cell::text(&p.name));
    // Property names are `BlockLegacyAuth<protocol>` / `BlockModernAuth<protocol>`.
    for (name, ..) in AUTH_POLICY_PROTOCOLS {
        o = o.with(legacy_name(name), Cell::Bool(p.block_legacy(name)));
    }
    for (name, ..) in AUTH_POLICY_PROTOCOLS {
        o = o.with(modern_name(name), Cell::Bool(p.block_modern(name)));
    }
    o
}

fn legacy_name(p: &str) -> &'static str {
    match p {
        "ActiveSync" => "BlockLegacyAuthActiveSync",
        "Autodiscover" => "BlockLegacyAuthAutodiscover",
        "Imap" => "BlockLegacyAuthImap",
        "Mapi" => "BlockLegacyAuthMapi",
        "OfflineAddressBook" => "BlockLegacyAuthOfflineAddressBook",
        "Pop" => "BlockLegacyAuthPop",
        "Rpc" => "BlockLegacyAuthRpc",
        _ => "BlockLegacyAuthWebServices",
    }
}

fn modern_name(p: &str) -> &'static str {
    match p {
        "ActiveSync" => "BlockModernAuthActiveSync",
        "Autodiscover" => "BlockModernAuthAutodiscover",
        "Imap" => "BlockModernAuthImap",
        "Mapi" => "BlockModernAuthMapi",
        "OfflineAddressBook" => "BlockModernAuthOfflineAddressBook",
        "Pop" => "BlockModernAuthPop",
        "Rpc" => "BlockModernAuthRpc",
        _ => "BlockModernAuthWebServices",
    }
}

/// The parameter names of the policy cmdlets.
pub(crate) fn policy_switches() -> Vec<&'static str> {
    AUTH_POLICY_PROTOCOLS
        .iter()
        .flat_map(|(n, ..)| [legacy_name(n), modern_name(n)])
        .collect()
}

fn switch_value(b: &Bound, name: &str) -> bool {
    b.switch(name)
}

pub(crate) async fn new_auth_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let name = b.str("Name").unwrap_or_default().to_owned();
    let mut all = ctx.store.edit_auth_policies().await?;
    if all.iter().any(|p| same(&p.name, &name)) {
        return Err(exists(ctx, &name, POLICIES));
    }
    let mut p = AuthPolicyRec {
        name,
        flags: -1,
        created: chrono::Utc::now().timestamp(),
    };
    for (n, ..) in AUTH_POLICY_PROTOCOLS {
        if b.has(legacy_name(n)) {
            p.set_block_legacy(n, switch_value(&b, legacy_name(n)));
        }
        if b.has(modern_name(n)) {
            p.set_block_modern(n, switch_value(&b, modern_name(n)));
        }
    }
    // `NewAuthPolicy.InternalValidate`
    if AUTH_POLICY_PROTOCOLS
        .iter()
        .any(|(n, ..)| p.block_legacy(n) && p.block_modern(n))
    {
        return Err(Error::new(
            "Cannot block both legacy and modern auth for a protocol",
        ));
    }
    all.push(p.clone());
    ctx.store.save_auth_policies(&all).await?;
    Ok(Out::list(vec![policy_obj(&p)]))
}

pub(crate) async fn get_auth_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let all = ctx.store.auth_policies().await?;
    let mut out: Vec<&AuthPolicyRec> = match b.str("Identity") {
        Some(i) => {
            let f: Vec<&AuthPolicyRec> = all.iter().filter(|p| same(&p.name, i)).collect();
            if f.is_empty() {
                return Err(not_found(ctx, i));
            }
            f
        }
        None => all.iter().collect(),
    };
    out.sort_by_key(|p| p.name.to_ascii_lowercase());
    Ok(Out::list(out.into_iter().map(policy_obj).collect()))
}

pub(crate) async fn set_auth_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = ctx.store.edit_auth_policies().await?;
    let Some(idx) = all.iter().position(|p| same(&p.name, &ident)) else {
        return Err(not_found(ctx, &ident));
    };
    let mut p = all[idx].clone();
    // `SetAuthPolicy.StampChangesOn`: a parameter that is present counts, whatever its value.
    let both_given = AUTH_POLICY_PROTOCOLS.iter().any(|(n, ..)| {
        (b.has(legacy_name(n)) && p.block_modern(n)) || (b.has(modern_name(n)) && p.block_legacy(n))
    });
    if both_given {
        return Err(Error::new(
            "Cannot block both legacy and modern auth for a protocol. Please Check the already existing policy using Get-AuthenticationPolicy",
        ));
    }
    if AUTH_POLICY_PROTOCOLS
        .iter()
        .any(|(n, ..)| b.has(legacy_name(n)) && b.has(modern_name(n)))
    {
        return Err(Error::new(
            "Cannot block both legacy and modern auth for a protocol.",
        ));
    }
    for (n, ..) in AUTH_POLICY_PROTOCOLS {
        if b.has(legacy_name(n)) {
            p.set_block_legacy(n, switch_value(&b, legacy_name(n)));
        }
        if b.has(modern_name(n)) {
            p.set_block_modern(n, switch_value(&b, modern_name(n)));
        }
    }
    all[idx] = p;
    ctx.store.save_auth_policies(&all).await?;
    Ok(Out::none())
}

pub(crate) async fn remove_auth_policy(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let ident = b.str("Identity").unwrap_or_default().to_owned();
    let mut all = ctx.store.edit_auth_policies().await?;
    let Some(pos) = all.iter().position(|p| same(&p.name, &ident)) else {
        return Err(not_found(ctx, &ident));
    };
    all.remove(pos);
    ctx.store.save_auth_policies(&all).await?;
    Ok(Out::none())
}

/// Resolves the name given to `-AuthenticationPolicy` / `-DefaultAuthenticationPolicy` to the policy's name.
pub(crate) async fn find_policy(ctx: &Ctx<'_>, ident: &str) -> Result<String, Error> {
    let all = ctx.store.auth_policies().await?;
    all.iter()
        .find(|p| same(&p.name, ident))
        .map(|p| p.name.clone())
        .ok_or_else(|| not_found(ctx, ident))
}

// ---------------------------------------------------------------- Organization config

/// The parameters that change `AdfsAuthenticationRawConfiguration` (`ADOrganizationConfig`, parameter set
/// `AdfsAuthenticationParameter`).
const ADFS_PARAMS: [&str; 4] = [
    "AdfsIssuer",
    "AdfsAudienceUris",
    "AdfsSignCertificateThumbprints",
    "AdfsEncryptCertificateThumbprint",
];

/// `Uri.ToString()` of an absolute URI: scheme and host in lower case, no default port, `/` for an empty path of a
/// hierarchical URI. `None` when the text is not an absolute URI (`Uri.TryCreate(s, UriKind.Absolute)`).
fn absolute_uri(s: &str) -> Option<String> {
    let (scheme, rest) = s.split_once(':')?;
    if rest.is_empty()
        || !scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        || s.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let Some(after) = rest.strip_prefix("//") else {
        return Some(format!("{scheme}:{rest}"));
    };
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let (auth, tail) = after.split_at(end);
    if auth.is_empty() && scheme != "file" {
        return None;
    }
    let mut auth = auth.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" | "ws" => Some(":80"),
        "https" | "wss" => Some(":443"),
        _ => None,
    };
    if let Some(p) = default_port
        && let Some(a) = auth.strip_suffix(p)
    {
        auth = a.to_owned();
    }
    let tail = if tail.is_empty() || tail.starts_with(['?', '#']) {
        format!("/{tail}")
    } else {
        tail.to_owned()
    };
    Some(format!("{scheme}://{auth}{tail}"))
}

fn bind_error(param: &str, text: &str) -> Error {
    Error::new(format!(
        "Cannot bind parameter '{param}' to the target. Exception setting \"{param}\": \"{text}\""
    ))
}

/// `ADOrganizationConfig.AdfsAudienceUris` setter: every URI is followed by its twin with or without the trailing
/// slash, unless the value has it already.
fn with_slash_twins(values: &[String]) -> Result<Vec<String>, Error> {
    let mut canon = Vec::new();
    for v in values {
        match absolute_uri(v) {
            Some(c) => canon.push(c),
            None => {
                return Err(bind_error(
                    "AdfsAudienceUris",
                    "This operation is not supported for a relative URI.",
                ));
            }
        }
    }
    let mut out: Vec<String> = Vec::new();
    let push = |s: String, out: &mut Vec<String>| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    for item in &canon {
        push(item.clone(), &mut out);
        if !item.to_ascii_lowercase().ends_with('/') {
            let twin = format!("{item}/");
            if !canon.contains(&twin) {
                push(twin, &mut out);
            }
        } else {
            let stripped = item[..item.len() - 1].to_owned();
            if !canon.contains(&absolute_uri(&stripped).unwrap_or_default()) {
                push(stripped, &mut out);
            }
        }
    }
    Ok(out)
}

fn org_obj(o: &ex_store::OAuthOrgRec, adfs: &ex_store::AdfsConfig, activity: (bool, u64)) -> Obj {
    Obj::new()
        .with("Name", Cell::text("First Organization"))
        .with("Identity", Cell::text("First Organization"))
        .with("MapiHttpEnabled", Cell::Bool(true))
        .with(
            "OAuth2ClientProfileEnabled",
            Cell::Bool(o.oauth2_client_profile_enabled),
        )
        .with(
            "DefaultAuthenticationPolicy",
            Cell::opt(o.default_authentication_policy.as_deref()),
        )
        .with(
            "ActivityBasedAuthenticationTimeoutInterval",
            Cell::text(super::quota::fmt_timespan(std::time::Duration::from_secs(
                activity.1,
            ))),
        )
        .with(
            "ActivityBasedAuthenticationTimeoutEnabled",
            Cell::Bool(!activity.0),
        )
        .with("AdfsIssuer", Cell::opt(adfs.issuer.as_deref()))
        .with(
            "AdfsAudienceUris",
            Cell::multi(adfs.audience_uris.iter().cloned()),
        )
        .with(
            "AdfsSignCertificateThumbprints",
            Cell::multi(adfs.sign_thumbprints.iter().cloned()),
        )
        .with(
            "AdfsEncryptCertificateThumbprint",
            Cell::opt(adfs.encrypt_thumbprint.as_deref()),
        )
}

/// The MailTips properties of `Get-OrganizationConfig` (`OrganizationConfigSchema.MailTips*`).
fn mailtips_cells(o: Obj, t: &ex_store::MailTipsOrg) -> Obj {
    o.with("MailTipsAllTipsEnabled", Cell::Bool(t.all_tips_enabled))
        .with("MailTipsExternalRecipientsTipsEnabled", Cell::Bool(t.external_recipients_tips_enabled))
        .with("MailTipsGroupMetricsEnabled", Cell::Bool(t.group_metrics_enabled))
        .with("MailTipsLargeAudienceThreshold", Cell::text(t.large_audience_threshold.to_string()))
        .with("MailTipsMailboxSourcedTipsEnabled", Cell::Bool(t.mailbox_sourced_tips_enabled))
}

pub(crate) async fn get_organization_config(ctx: &mut Ctx<'_>, _b: Bound) -> Result<Out, Error> {
    let o = ctx.store.oauth_org().await?;
    let adfs = ctx.store.adfs_config().await?;
    let activity = ctx.store.activity_timeout().await?;
    let tips = ctx.store.mailtips_org().await?;
    Ok(Out::list(vec![mailtips_cells(org_obj(&o, &adfs, activity), &tips)]))
}

pub(crate) async fn set_organization_config(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let mut o = ctx.store.edit_oauth_org().await?;
    let mut adfs = ctx.store.adfs_config().await?;
    let adfs_before = adfs.clone();
    let touched = ADFS_PARAMS.iter().any(|n| b.has(n));

    // The parameter setters (`ADOrganizationConfig`): a value the property's constraints refuse is a binding error.
    if b.is_null("AdfsIssuer") {
        adfs.issuer = None;
    } else if let Some(v) = b.str("AdfsIssuer") {
        adfs.issuer = Some(absolute_uri(v).ok_or_else(|| {
            bind_error("AdfsIssuer", &format!("The property value you specified, \"{v}\" is invalid. Please check the value and provide a valid URL Absolute."))
        })?);
    }
    if let Some(m) = b.multi("AdfsAudienceUris") {
        adfs.audience_uris =
            with_slash_twins(&apply_multi(std::mem::take(&mut adfs.audience_uris), m))?;
    }
    if let Some(m) = b.multi("AdfsSignCertificateThumbprints") {
        adfs.sign_thumbprints = apply_multi(std::mem::take(&mut adfs.sign_thumbprints), m);
    }
    if b.is_null("AdfsEncryptCertificateThumbprint") {
        adfs.encrypt_thumbprint = None;
    } else if let Some(v) = b.str("AdfsEncryptCertificateThumbprint") {
        adfs.encrypt_thumbprint = (!v.is_empty()).then(|| v.to_owned());
    }
    let mut interval = None;
    if let Some(v) = b.str("ActivityBasedAuthenticationTimeoutInterval") {
        let d = super::quota::parse_timespan("ActivityBasedAuthenticationTimeoutInterval", v)?;
        if !(ex_store::adfs::MIN_ACTIVITY_TIMEOUT_SECS..=ex_store::adfs::MAX_ACTIVITY_TIMEOUT_SECS)
            .contains(&d.as_secs())
        {
            return Err(bind_error(
                "ActivityBasedAuthenticationTimeoutInterval",
                &format!(
                    "The property, ({}), is out of range. The valid range is from 00:05:00 to 08:00:00.",
                    super::quota::fmt_timespan(d)
                ),
            ));
        }
        interval = Some(d.as_secs());
    }
    let enabled = b.bool("ActivityBasedAuthenticationTimeoutEnabled");
    let mut tips = ctx.store.mailtips_org().await?;
    let tips_before = tips;
    if let Some(n) = b.int("MailTipsLargeAudienceThreshold") {
        if !(0..=i64::from(ex_store::mailtips::MAX_LARGE_AUDIENCE_THRESHOLD)).contains(&n) {
            return Err(bind_error("MailTipsLargeAudienceThreshold", &format!("The property, ({n}), is out of range. The valid range is from 0 to {}.", ex_store::mailtips::MAX_LARGE_AUDIENCE_THRESHOLD)));
        }
        tips.large_audience_threshold = n as u32;
    }
    for (name, field) in [
        ("MailTipsAllTipsEnabled", &mut tips.all_tips_enabled),
        ("MailTipsExternalRecipientsTipsEnabled", &mut tips.external_recipients_tips_enabled),
        ("MailTipsGroupMetricsEnabled", &mut tips.group_metrics_enabled),
        ("MailTipsMailboxSourcedTipsEnabled", &mut tips.mailbox_sourced_tips_enabled),
    ] {
        if let Some(v) = b.bool(name) {
            *field = v;
        }
    }

    if let Some(v) = b.bool("OAuth2ClientProfileEnabled") {
        o.oauth2_client_profile_enabled = v;
    }
    // `SetOrganizationConfig.PrepareDataObject`: the policy is looked up before the object is validated.
    if b.is_null("DefaultAuthenticationPolicy") {
        o.default_authentication_policy = None;
    } else if let Some(v) = b.str("DefaultAuthenticationPolicy") {
        o.default_authentication_policy = Some(find_policy(ctx, v).await?);
    }
    // `Organization.Validate` (AdfsAuthenticationConfig.Validate): every error is reported, with the property name the
    // shell appends to a DataValidationException.
    if touched {
        let errors = adfs.validate_modified();
        if !errors.is_empty() {
            return Err(Error::new(
                errors
                    .iter()
                    .map(|(p, e)| format!("{e} Property Name: {p}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ));
        }
    }
    ctx.store.save_oauth_org(&o).await?;
    ctx.store.change_mailtips_org(&tips_before, &tips).await?;
    if touched {
        let (audiences, thumbprints) = (super::common::is_replaced(&b, "AdfsAudienceUris"), super::common::is_replaced(&b, "AdfsSignCertificateThumbprints"));
        ctx.store.change_adfs_config(&adfs_before, &adfs, audiences, thumbprints).await?;
    }
    if enabled.is_some() || interval.is_some() {
        ctx.store
            .set_activity_timeout(enabled.map(|e| !e), interval)
            .await?;
    }
    // Exchange also warns that IIS must be restarted (`NeedIisRestartWarning`); there is no IIS here (analysis/24-owa-adfs.md).
    Ok(Out::none())
}
