//! The settings behind Exchange's AD FS claims sign-in for Outlook on the web: the organization's
//! `AdfsAuthenticationConfig` (`Set-OrganizationConfig -AdfsIssuer / -AdfsAudienceUris / -AdfsSignCertificateThumbprints /
//! -AdfsEncryptCertificateThumbprint`, `-ActivityBasedAuthenticationTimeoutInterval` / `...Disabled`) and the
//! authentication flags of the OWA virtual directory (`Set-OwaVirtualDirectory -AdfsAuthentication ...`).
//!
//! Exchange keeps the first group as one base64 XML string (`msExchAdfsAuthenticationRawConfiguration`, see
//! `AdfsAuthenticationConfig`) and the second on the `ADOwaVirtualDirectory`; here both are directory settings.

use crate::{Result, Store};

pub(crate) const ISSUER: &str = "org.adfs.issuer";
pub(crate) const AUDIENCES: &str = "org.adfs.audience_uris";
pub(crate) const SIGN_THUMBPRINTS: &str = "org.adfs.sign_thumbprints";
pub(crate) const ENCRYPT_THUMBPRINT: &str = "org.adfs.encrypt_thumbprint";
const ACTIVITY_DISABLED: &str = "org.activity_timeout_disabled";
const ACTIVITY_SECS: &str = "org.activity_timeout_secs";
pub(crate) const VDIR: &str = "vdir.owa.";

/// `OrganizationSchema.ActivityBasedAuthenticationTimeoutInterval` default: 6 hours (range 5 minutes to 8 hours).
pub const DEFAULT_ACTIVITY_TIMEOUT_SECS: u64 = 6 * 3600;
pub const MIN_ACTIVITY_TIMEOUT_SECS: u64 = 5 * 60;
pub const MAX_ACTIVITY_TIMEOUT_SECS: u64 = 8 * 3600;

/// `AdfsAuthenticationConfig`: what the organization trusts for the claims sign-in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdfsConfig {
    /// `wsFederation/@issuer`: the passive endpoint of the identity provider (`https://adfs.contoso.com/adfs/ls/`).
    pub issuer: Option<String>,
    /// `audienceUris/add/@value`.
    pub audience_uris: Vec<String>,
    /// `trustedIssuers/add/@thumbprint`: SHA-1 thumbprints of the token signing certificates.
    pub sign_thumbprints: Vec<String>,
    /// `serviceCertificate/certificateReference/@findValue`: the certificate encrypted assertions are decrypted with.
    pub encrypt_thumbprint: Option<String>,
}

fn absolute_uri(s: &str) -> bool {
    // `Uri.TryCreate(s, UriKind.Absolute, ...)`: a scheme, then something.
    let Some((scheme, rest)) = s.split_once(':') else {
        return false;
    };
    !rest.is_empty()
        && scheme
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

impl AdfsConfig {
    /// `AdfsAuthenticationConfig.Validate`: the errors Exchange reports for the configuration string; empty when valid.
    /// A configuration that has not been touched at all (no issuer, no values) is valid: ADFS is just not configured.
    pub fn validate(&self) -> Vec<String> {
        if self.is_empty() {
            return Vec::new();
        }
        self.validate_modified()
            .into_iter()
            .map(|(_, e)| e)
            .collect()
    }

    /// The same checks for a configuration a task has just modified: `Organization.Validate` runs them whenever
    /// `AdfsAuthenticationRawConfiguration` changed, and every Adfs setter creates the default template, so even an
    /// empty configuration is invalid then. Each error carries its property (`PropertyValidationError`).
    pub fn validate_modified(&self) -> Vec<(&'static str, String)> {
        const AUD: &str = "AdfsAudienceUris";
        const SIGN: &str = "AdfsSignCertificateThumbprints";
        let mut e: Vec<(&'static str, String)> = Vec::new();
        if self.audience_uris.is_empty() {
            e.push((AUD, "The ADFS Authentication Configuration string must contain at least one audience Uri.".into()));
        }
        let mut seen: Vec<&str> = Vec::new();
        for a in &self.audience_uris {
            if !absolute_uri(a) {
                e.push((AUD, format!("The audience Uri '{a}' in ADFS Authentication Configuration string is not a valid absolute Uri.")));
            } else if seen.iter().any(|s| s.eq_ignore_ascii_case(a)) {
                e.push((
                    AUD,
                    format!("The configuration contains duplicated audience uri '{a}'."),
                ));
            } else {
                seen.push(a);
            }
        }
        if self.sign_thumbprints.is_empty() {
            e.push((SIGN, "The ADFS Authentication Configuration string must contain at least one trusted issuer.".into()));
        }
        for t in &self.sign_thumbprints {
            if t.is_empty() {
                e.push((SIGN, format!("The trumbprint '{t}' of sign certificate in ADFS Authentication Configuration string is not a valid thumbprint string.")));
            }
        }
        if !self.issuer.as_deref().is_some_and(absolute_uri) {
            e.push(("AdfsIssuer", "The value of issuer attribute in ADFS Authentication Configuration string is invalid.".into()));
        }
        e
    }

    pub fn is_empty(&self) -> bool {
        self.issuer.is_none()
            && self.audience_uris.is_empty()
            && self.sign_thumbprints.is_empty()
            && self.encrypt_thumbprint.is_none()
    }

    /// `AdfsFederationAuthModule.InitStaticVariables`: the module is active only with a complete configuration
    /// (issuer, an audience and a trusted signing certificate); anything less leaves ADFS off (fail closed).
    pub fn usable(&self) -> bool {
        !self.is_empty() && self.validate().is_empty()
    }
}

/// Authentication flags of the OWA virtual directory. `None`: not set, the server's default applies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OwaVdirAuth {
    pub adfs: Option<bool>,
    pub forms: Option<bool>,
    pub basic: Option<bool>,
    pub windows: Option<bool>,
    pub oauth: Option<bool>,
}

fn flag(v: Option<String>) -> Option<bool> {
    v.map(|v| v.eq_ignore_ascii_case("true"))
}

fn list(v: Option<String>) -> Vec<String> {
    v.and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default()
}

impl Store {
    /// The organization's `AdfsAuthenticationConfig` (empty when never set).
    pub async fn adfs_config(&self) -> Result<AdfsConfig> {
        Ok(AdfsConfig {
            issuer: self.dir_meta(ISSUER).await?.filter(|s| !s.is_empty()),
            audience_uris: list(self.dir_meta(AUDIENCES).await?),
            sign_thumbprints: list(self.dir_meta(SIGN_THUMBPRINTS).await?),
            encrypt_thumbprint: self
                .dir_meta(ENCRYPT_THUMBPRINT)
                .await?
                .filter(|s| !s.is_empty()),
        })
    }

    /// Stores the configuration without validating it: the caller (`Set-OrganizationConfig`) validates with
    /// [`AdfsConfig::validate`] and reports Exchange's errors first.
    pub async fn set_adfs_config(&self, c: &AdfsConfig) -> Result<()> {
        let json = |v: &Vec<String>| {
            if v.is_empty() {
                None
            } else {
                Some(serde_json::to_string(v).unwrap_or_default())
            }
        };
        self.set_dir_meta(ISSUER, c.issuer.as_deref()).await?;
        self.set_dir_meta(AUDIENCES, json(&c.audience_uris).as_deref())
            .await?;
        self.set_dir_meta(SIGN_THUMBPRINTS, json(&c.sign_thumbprints).as_deref())
            .await?;
        self.set_dir_meta(ENCRYPT_THUMBPRINT, c.encrypt_thumbprint.as_deref())
            .await
    }

    /// `ActivityBasedAuthenticationTimeoutDisabled` (default false) and `...Interval` in seconds (default 6 hours).
    pub async fn activity_timeout(&self) -> Result<(bool, u64)> {
        let disabled = flag(self.dir_meta(ACTIVITY_DISABLED).await?).unwrap_or(false);
        let secs = self
            .dir_meta(ACTIVITY_SECS)
            .await?
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_ACTIVITY_TIMEOUT_SECS);
        Ok((disabled, secs))
    }

    pub async fn set_activity_timeout(
        &self,
        disabled: Option<bool>,
        secs: Option<u64>,
    ) -> Result<()> {
        if let Some(d) = disabled {
            self.set_dir_meta(ACTIVITY_DISABLED, Some(if d { "True" } else { "False" }))
                .await?;
        }
        if let Some(s) = secs {
            self.set_dir_meta(ACTIVITY_SECS, Some(&s.to_string()))
                .await?;
        }
        Ok(())
    }

    /// The authentication flags of the OWA virtual directory as set by `Set-OwaVirtualDirectory`.
    pub async fn owa_vdir_auth(&self) -> Result<OwaVdirAuth> {
        Ok(OwaVdirAuth {
            adfs: flag(self.dir_meta(&format!("{VDIR}adfs")).await?),
            forms: flag(self.dir_meta(&format!("{VDIR}forms")).await?),
            basic: flag(self.dir_meta(&format!("{VDIR}basic")).await?),
            windows: flag(self.dir_meta(&format!("{VDIR}windows")).await?),
            oauth: flag(self.dir_meta(&format!("{VDIR}oauth")).await?),
        })
    }

    pub async fn set_owa_vdir_auth(&self, a: &OwaVdirAuth) -> Result<()> {
        for (name, v) in [
            ("adfs", a.adfs),
            ("forms", a.forms),
            ("basic", a.basic),
            ("windows", a.windows),
            ("oauth", a.oauth),
        ] {
            self.set_dir_meta(
                &format!("{VDIR}{name}"),
                v.map(|b| if b { "True" } else { "False" }),
            )
            .await?;
        }
        Ok(())
    }
}

/// The default value of `Set-MapiVirtualDirectory -IISAuthenticationMethods` (`CreateAndConfigureLocalMapiHttpFrontEnd`
/// defaults: NTLM, OAuth, Negotiate).
pub const MAPI_DEFAULT_IIS_METHODS: &[&str] = &["Ntlm", "OAuth", "Negotiate"];

impl Store {
    /// Whether the OAuth module (`OAuthAuthModule`) is on for a virtual directory (`autodiscover`, `ews`, `oab`,
    /// `activesync`, `mapi`). `None`: never set, Exchange's default (on) applies.
    pub async fn vdir_oauth(&self, vdir: &str) -> Result<Option<bool>> {
        if vdir == "mapi" {
            return Ok(self.mapi_iis_methods().await?.map(|m| m.iter().any(|x| x.eq_ignore_ascii_case("OAuth"))));
        }
        Ok(flag(self.dir_meta(&format!("vdir.oauth.{vdir}")).await?))
    }

    /// The module state the HTTP front end acts on: on unless an administrator turned it off.
    pub async fn vdir_oauth_enabled(&self, vdir: &str) -> Result<bool> {
        Ok(self.vdir_oauth(vdir).await?.unwrap_or(true))
    }

    pub async fn set_vdir_oauth(&self, vdir: &str, on: bool) -> Result<()> {
        self.set_dir_meta(&format!("vdir.oauth.{vdir}"), Some(if on { "True" } else { "False" })).await
    }

    /// The MAPI virtual directory's `IISAuthenticationMethods` (`None`: never set, [`MAPI_DEFAULT_IIS_METHODS`]).
    pub async fn mapi_iis_methods(&self) -> Result<Option<Vec<String>>> {
        Ok(self
            .dir_meta("vdir.mapi.iis")
            .await?
            .map(|s| s.split(',').filter(|x| !x.is_empty()).map(str::to_owned).collect()))
    }

    pub async fn set_mapi_iis_methods(&self, methods: &[String]) -> Result<()> {
        self.set_dir_meta("vdir.mapi.iis", Some(&methods.join(","))).await
    }
}

/// Everything the sign-in needs, read with one query.
#[derive(Debug, Clone, Default)]
pub struct AdfsState {
    pub config: AdfsConfig,
    pub vdir: OwaVdirAuth,
    /// `ActivityBasedAuthenticationTimeoutDisabled`, `ActivityBasedAuthenticationTimeoutInterval` in seconds.
    pub activity_disabled: bool,
    pub activity_secs: u64,
}

impl Store {
    /// One read of the organization's ADFS configuration, the OWA virtual directory flags and the activity timeout.
    pub async fn adfs_state(&self) -> Result<AdfsState> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value FROM dir_meta WHERE key LIKE 'vdir.owa.%' OR key LIKE 'org.adfs.%' OR key LIKE 'org.activity_timeout%'")
            .fetch_all(self.pool())
            .await?;
        let get = |k: &str| rows.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let vflag = |n: &str| flag(get(&format!("{VDIR}{n}")));
        Ok(AdfsState {
            config: AdfsConfig {
                issuer: get(ISSUER).filter(|s| !s.is_empty()),
                audience_uris: list(get(AUDIENCES)),
                sign_thumbprints: list(get(SIGN_THUMBPRINTS)),
                encrypt_thumbprint: get(ENCRYPT_THUMBPRINT).filter(|s| !s.is_empty()),
            },
            vdir: OwaVdirAuth {
                adfs: vflag("adfs"),
                forms: vflag("forms"),
                basic: vflag("basic"),
                windows: vflag("windows"),
                oauth: vflag("oauth"),
            },
            activity_disabled: flag(get(ACTIVITY_DISABLED)).unwrap_or(false),
            activity_secs: get(ACTIVITY_SECS)
                .and_then(|v| v.parse().ok())
                .unwrap_or(DEFAULT_ACTIVITY_TIMEOUT_SECS),
        })
    }
}

impl Store {
    /// `Set-ActiveSyncVirtualDirectory -ClientCertAuth` (`Ignore`, `Accepted`, `Required`); `None`: never set (Ignore).
    pub async fn vdir_client_cert_auth(&self, vdir: &str) -> Result<Option<String>> {
        self.dir_meta(&format!("vdir.clientcert.{vdir}")).await
    }

    pub async fn set_vdir_client_cert_auth(&self, vdir: &str, mode: &str) -> Result<()> {
        self.set_dir_meta(&format!("vdir.clientcert.{vdir}"), Some(mode)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_follows_adfs_authentication_config() {
        assert!(AdfsConfig::default().validate().is_empty());
        assert!(!AdfsConfig::default().usable());
        let ok = AdfsConfig {
            issuer: Some("https://adfs.contoso.com/adfs/ls/".into()),
            audience_uris: vec!["https://mail.contoso.com/owa/".into()],
            sign_thumbprints: vec!["AB".into()],
            encrypt_thumbprint: None,
        };
        assert!(ok.validate().is_empty() && ok.usable());
        let bad = AdfsConfig {
            issuer: Some("nope".into()),
            audience_uris: vec!["x".into(), "x".into()],
            ..Default::default()
        };
        let e = bad.validate().join("|");
        assert!(
            e.contains("not a valid absolute Uri")
                && e.contains("at least one trusted issuer")
                && e.contains("issuer attribute"),
            "{e}"
        );
        let dup = AdfsConfig {
            audience_uris: vec!["urn:a".into(), "URN:A".into()],
            ..ok.clone()
        };
        assert!(dup.validate()[0].contains("duplicated audience uri"));
    }
}
