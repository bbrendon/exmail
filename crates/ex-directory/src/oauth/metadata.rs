//! Auth metadata documents: which of the three formats a URL points to, and what each contains.
//!
//! The URL alone decides the format: `federationmetadata` is WS-Federation metadata (AD FS), `metadata/json/1` the
//! Exchange/ACS JSON document, `openid-configuration` an OpenID Connect discovery document whose `jwks_uri` holds
//! the keys. Anything else is read as the JSON document (`AcquireMetadata`'s default branch).

use super::http::{FetchError, FetchOptions, get};
use ex_store::RsaKeyRec;
use quick_xml::{Reader, events::Event};
use serde::Deserialize;

/// `AuthMetadataConstants`.
const KEY_USAGE: &str = "signing";
const SIGNING_KEY_TYPE: &str = "x509Certificate";
const PROTOCOL: &str = "OAuth2";
const ISSUING_ENDPOINT_USAGE: &str = "issuance";
const OIDC_KEY_USAGE: &str = "sig";
const RSA_KEY_TYPE: &str = "RSA";
const TENANT_ID_TEMPLATE: &str = "{tenantid}";
const SELF_ISSUING_VERSION: &str = "Exchange/1.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocType {
    Unknown,
    OAuthS2SV1,
    WsFed,
    OpenIdConnect,
}

/// What a metadata document says (`AuthMetadata`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthMetadata {
    pub service_name: String,
    pub realm: Option<String>,
    pub issuer: Option<String>,
    pub deployment_id: Option<String>,
    /// Base64 DER certificates (`CertificateStrings`).
    pub certificates: Vec<String>,
    pub rsa_keys: Vec<RsaKeyRec>,
    pub issuing_endpoint: Option<String>,
    pub authorization_endpoint: Option<String>,
    pub keys_endpoint: Option<String>,
}

/// `AuthMetadataParserException` / `AuthMetadataClientException`: the text Exchange shows.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MetadataError {
    /// `AuthMetadataClientException`: the document could not be downloaded.
    #[error("{0}")]
    Client(String),
    /// `AuthMetadataParserException`: the document is not usable.
    #[error("{0}")]
    Parser(String),
}

const E_EMPTY: &str = "The content of the auth metadata document is empty.";
const E_PARSE: &str = "Cannot parse auth metadata document.";
const E_NO_KEY: &str = "The auth metadata document does not contain any valid signing key.";
const E_NO_ISSUING: &str =
    "The auth metadata document does not contain any valid token issuing endpoint.";
const E_NO_SERVICE: &str = "Cannot resolve service name from the auth metadata document.";
const E_NO_ISSUER: &str = "Cannot resolve issuer from the auth metadata document.";

fn parser<T>(m: &str) -> Result<T, MetadataError> {
    Err(MetadataError::Parser(m.to_owned()))
}

/// `AuthMetadataParser.DecideMetadataDocumentType`: case-insensitive substring of the URL.
pub fn decide(url: &str) -> Result<DocType, String> {
    if url.is_empty() {
        return Err("Metadata endpoint url cannot be null".into());
    }
    let u = url.to_ascii_lowercase();
    Ok(if u.contains("federationmetadata") {
        DocType::WsFed
    } else if u.contains("metadata/json/1") {
        DocType::OAuthS2SV1
    } else if u.contains("openid-configuration") {
        DocType::OpenIdConnect
    } else {
        DocType::Unknown
    })
}

// ---- JSON documents (the JavaScriptSerializer types)

#[derive(Deserialize, Default)]
struct JsonDoc {
    version: Option<String>,
    #[serde(rename = "serviceName")]
    service_name: Option<String>,
    issuer: Option<String>,
    realm: Option<String>,
    #[serde(rename = "deploymentId")]
    deployment_id: Option<String>,
    endpoints: Option<Vec<JsonEndpoint>>,
    keys: Option<Vec<JsonKey>>,
}
#[derive(Deserialize, Default)]
struct JsonEndpoint {
    location: Option<String>,
    protocol: Option<String>,
    usage: Option<String>,
}
#[derive(Deserialize, Default)]
struct JsonKey {
    usage: Option<String>,
    keyvalue: Option<JsonKeyValue>,
}
#[derive(Deserialize, Default)]
struct JsonKeyValue {
    #[serde(rename = "type")]
    ty: Option<String>,
    value: Option<String>,
}

#[derive(Deserialize, Default)]
struct OidcDoc {
    issuer: Option<String>,
    token_endpoint: Option<String>,
    authorization_endpoint: Option<String>,
    jwks_uri: Option<String>,
}
#[derive(Deserialize, Default)]
struct OidcKeys {
    keys: Option<Vec<OidcKey>>,
}
#[derive(Deserialize, Default)]
struct OidcKey {
    kty: Option<String>,
    #[serde(rename = "use")]
    usage: Option<String>,
    kid: Option<String>,
    n: Option<String>,
    e: Option<String>,
    x5c: Option<Vec<String>>,
}

/// `AuthMetadataParser.GetDocument<T>`.
fn document<T: serde::de::DeserializeOwned>(content: &str) -> Result<T, MetadataError> {
    if content.is_empty() {
        return parser(E_EMPTY);
    }
    serde_json::from_str(content).map_err(|_| MetadataError::Parser(E_PARSE.to_owned()))
}

fn eq(a: &Option<String>, b: &str) -> bool {
    a.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(b))
}

fn non_empty(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

/// `AuthMetadataParser.GetAuthMetadata`.
pub fn parse_v1_json(
    content: &str,
    require_issuing_endpoint: bool,
) -> Result<AuthMetadata, MetadataError> {
    let doc: JsonDoc = document(content)?;
    let mut m = AuthMetadata::default();
    // ExtractServiceNameRealmAndIssuer
    if doc.version.as_deref() == Some(SELF_ISSUING_VERSION) {
        m.service_name = doc.service_name.clone().unwrap_or_default();
        m.issuer = doc.issuer.clone();
        m.realm = doc.realm.clone();
        m.deployment_id = doc.deployment_id.clone();
        if m.issuer.as_deref().unwrap_or("").is_empty() {
            return parser(E_NO_ISSUER);
        }
    } else if let Some((svc, realm)) = split_service_and_realm(doc.issuer.as_deref()) {
        m.service_name = svc;
        m.realm = Some(realm);
    } else if non_empty(&doc.service_name).is_some() {
        m.service_name = doc.service_name.clone().unwrap_or_default();
        m.realm = doc.realm.clone();
    }
    if m.service_name.is_empty() {
        return parser(E_NO_SERVICE);
    }
    let Some(keys) = doc.keys else {
        return parser(E_NO_KEY);
    };
    let certs: Vec<String> = keys
        .iter()
        .filter(|k| eq(&k.usage, KEY_USAGE))
        .filter_map(|k| k.keyvalue.as_ref())
        .filter(|v| eq(&v.ty, SIGNING_KEY_TYPE))
        .filter_map(|v| non_empty(&v.value).map(str::to_owned))
        .collect();
    if certs.is_empty() {
        return parser(E_NO_KEY);
    }
    m.certificates = certs;
    if let Some(eps) = doc.endpoints {
        m.issuing_endpoint = eps
            .iter()
            .filter(|e| eq(&e.protocol, PROTOCOL) && eq(&e.usage, ISSUING_ENDPOINT_USAGE))
            .find_map(|e| non_empty(&e.location).map(str::to_owned));
    }
    if require_issuing_endpoint && m.issuing_endpoint.is_none() {
        return parser(E_NO_ISSUING);
    }
    Ok(m)
}

/// `TryExtractServiceNameAndRealm`: `service@realm`.
fn split_service_and_realm(issuer: Option<&str>) -> Option<(String, String)> {
    let i = issuer?;
    let at = i.find('@')?;
    let svc = &i[..at];
    (!svc.is_empty()).then(|| (svc.to_owned(), i[at + 1..].to_owned()))
}

/// `TryExtractUrlFormatServiceNameAndRealm`: the issuer URL is the service name; the realm is the first path
/// segment when it is a GUID.
fn url_service_and_realm(issuer: &str) -> Option<(String, Option<String>)> {
    if issuer.is_empty() {
        return None;
    }
    let uri: hyper::Uri = issuer.parse().ok()?;
    if !matches!(uri.scheme_str(), Some("https" | "http")) || uri.authority().is_none() {
        return None;
    }
    let mut realm = None;
    // `val.Segments.Length > 1` (Segments[0] is "/"): there is at least one non-empty path segment.
    if !issuer.contains(TENANT_ID_TEMPLATE)
        && let Some(seg) = uri
            .path()
            .trim_start_matches('/')
            .split('/')
            .next()
            .filter(|s| !s.is_empty() && uri.path().len() > 1)
        && is_guid(seg)
    {
        realm = Some(seg.to_owned());
    }
    Some((issuer.to_owned(), realm))
}

/// `Guid.TryParse`: 32 hex digits, optionally dashed (8-4-4-4-12), optionally in braces or parentheses.
pub fn is_guid(s: &str) -> bool {
    let t = s.trim();
    let t = t
        .strip_prefix('{')
        .and_then(|x| x.strip_suffix('}'))
        .or_else(|| t.strip_prefix('(').and_then(|x| x.strip_suffix(')')))
        .unwrap_or(t);
    let hex = |p: &str| p.chars().all(|c| c.is_ascii_hexdigit());
    let parts: Vec<&str> = t.split('-').collect();
    if parts.len() == 5 {
        return [8, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && hex(p));
    }
    t.len() == 32 && hex(t)
}

/// `AuthMetadataParser.GetOpenIdConnectAuthMetadata`.
pub fn parse_oidc(
    content: &str,
    require_issuing_endpoint: bool,
) -> Result<AuthMetadata, MetadataError> {
    let doc: OidcDoc = document(content)?;
    let mut m = AuthMetadata::default();
    if let Some(t) = non_empty(&doc.token_endpoint) {
        m.issuing_endpoint = Some(t.trim().to_owned());
    }
    if require_issuing_endpoint && m.issuing_endpoint.is_none() {
        return parser(E_NO_ISSUING);
    }
    if let Some((svc, realm)) = doc.issuer.as_deref().and_then(url_service_and_realm) {
        m.service_name = svc;
        m.realm = realm;
    }
    if m.service_name.is_empty() {
        return parser(E_NO_SERVICE);
    }
    if let Some(k) = non_empty(&doc.jwks_uri) {
        m.keys_endpoint = Some(k.trim().to_owned());
    }
    if m.keys_endpoint.is_none() {
        return parser(E_NO_KEY);
    }
    if let Some(a) = non_empty(&doc.authorization_endpoint) {
        m.authorization_endpoint = Some(a.trim().to_owned());
    }
    if m.authorization_endpoint.is_none() {
        return parser(E_NO_ISSUING);
    }
    Ok(m)
}

/// `AuthMetadataParser.GetOpenIdConnectKeys`: the `x5c[0]` certificates and the bare RSA keys of `use=sig` keys.
pub fn parse_oidc_keys(content: &str, mut m: AuthMetadata) -> Result<AuthMetadata, MetadataError> {
    let doc: OidcKeys = document(content)?;
    let Some(keys) = doc.keys else {
        return parser(E_NO_KEY);
    };
    let sig =
        |k: &&OidcKey| non_empty(&k.usage).is_some_and(|u| u.eq_ignore_ascii_case(OIDC_KEY_USAGE));
    let certs: Vec<String> = keys
        .iter()
        .filter(sig)
        .filter_map(|k| k.x5c.as_ref()?.first().cloned())
        .collect();
    let rsa: Vec<RsaKeyRec> = keys
        .iter()
        .filter(sig)
        .filter(|k| {
            k.kty
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case(RSA_KEY_TYPE))
        })
        .filter(|k| {
            k.n.as_deref().is_some_and(|n| !n.trim().is_empty())
                && k.e.as_deref().is_some_and(|e| !e.trim().is_empty())
        })
        .map(|k| RsaKeyRec {
            exponent: k.e.clone().unwrap_or_default(),
            modulus: k.n.clone().unwrap_or_default(),
            kid: k.kid.clone().unwrap_or_default(),
        })
        .collect();
    if certs.is_empty() && rsa.is_empty() {
        return parser(E_NO_KEY);
    }
    m.certificates = certs;
    m.rsa_keys = rsa;
    Ok(m)
}

/// `AuthMetadataParser.GetWSFederationMetadata`: the entity ID is the service name, the signing certificates of
/// the first `SecurityTokenServiceDescriptor` are the keys.
pub fn parse_wsfed(content: &str) -> Result<AuthMetadata, MetadataError> {
    let bad = || MetadataError::Parser(E_PARSE.to_owned());
    let mut r = Reader::from_str(content);
    let mut entity_id: Option<String> = None;
    let mut in_sts = false;
    let mut sts_seen = false;
    let mut key_signing = false;
    let mut in_cert = false;
    let mut depth_sts = 0usize;
    let mut depth = 0usize;
    let mut certs = Vec::new();
    let mut text = String::new();
    loop {
        match r.read_event().map_err(|_| bad())? {
            Event::Start(e) | Event::Empty(e) => {
                let name = e.local_name().as_ref().to_owned();
                let attr = |n: &str| -> Option<String> {
                    e.attributes()
                        .flatten()
                        .find(|a| a.key.local_name().as_ref() == n)
                        .map(|a| a.value.into_owned())
                };
                if name == "EntityDescriptor" && entity_id.is_none() {
                    entity_id = attr("entityID");
                }
                let sts_type = name == "SecurityTokenServiceDescriptor"
                    || (name == "RoleDescriptor"
                        && attr("type").is_some_and(|t| t.ends_with("SecurityTokenServiceType")));
                if sts_type && !sts_seen {
                    in_sts = true;
                    sts_seen = true;
                    depth_sts = depth;
                }
                if in_sts && name == "KeyDescriptor" {
                    key_signing = attr("use").is_some_and(|u| u == "signing");
                }
                if in_sts && key_signing && name == "X509Certificate" {
                    in_cert = true;
                    text.clear();
                }
                depth += 1;
            }
            Event::Text(t) if in_cert => text.push_str(&t.xml10_content()),
            Event::End(e) => {
                depth = depth.saturating_sub(1);
                let name = e.local_name().as_ref().to_owned();
                if in_cert && name == "X509Certificate" {
                    in_cert = false;
                    let c: String = text.split_whitespace().collect();
                    if !c.is_empty() {
                        certs.push(c);
                    }
                }
                if name == "KeyDescriptor" {
                    key_signing = false;
                }
                if in_sts && depth == depth_sts {
                    in_sts = false;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    // `Enumerable.First(...)` over the descriptors throws (a `SystemException`) when there is none.
    let Some(entity) = entity_id.filter(|_| sts_seen) else {
        return Err(bad());
    };
    let mut m = AuthMetadata {
        certificates: certs,
        ..Default::default()
    };
    match url_service_and_realm(&entity) {
        Some((svc, realm)) => {
            m.service_name = svc;
            m.realm = realm;
        }
        None => m.service_name = entity,
    }
    if m.service_name.is_empty() {
        return parser(E_NO_SERVICE);
    }
    Ok(m)
}

/// `AuthMetadataParser.SetEndpointsIfWSFed`: AD FS and Azure AD publish no endpoints in federation metadata;
/// they are at fixed paths of the same authority (`/adfs/oauth2/...`, `/common/oauth2/...`).
pub fn set_endpoints_if_wsfed(m: &mut AuthMetadata, ty: &str, url: &str) {
    if decide(url) == Ok(DocType::WsFed)
        && let Ok(uri) = url.parse::<hyper::Uri>()
        && let (Some(scheme), Some(auth)) = (uri.scheme_str(), uri.authority())
    {
        // `Uri.GetLeftPart(UriPartial.Authority)`
        let seg = if ty == "ADFS" { "adfs" } else { "common" };
        m.authorization_endpoint = Some(format!("{scheme}://{auth}/{seg}/oauth2/authorize"));
        m.issuing_endpoint = Some(format!("{scheme}://{auth}/{seg}/oauth2/token"));
    }
}

fn client_error(url: &str, e: &FetchError) -> MetadataError {
    MetadataError::Client(format!(
        "Cannot acquire auth metadata document from '{url}'. Error: {}.",
        e.0.trim_end_matches('.')
    ))
}

/// `AuthMetadataClient.AcquireMetadata`: downloads and parses by document type.
pub async fn acquire(
    url: &str,
    require_issuing_endpoint: bool,
    opts: &FetchOptions,
) -> Result<AuthMetadata, MetadataError> {
    let ty = decide(url).map_err(MetadataError::Parser)?;
    let content = get(url, opts).await.map_err(|e| client_error(url, &e))?;
    match ty {
        DocType::WsFed => parse_wsfed(&content),
        DocType::OpenIdConnect => {
            let m = parse_oidc(&content, require_issuing_endpoint)?;
            let keys_url = m.keys_endpoint.clone().unwrap_or_default();
            let keys = get(&keys_url, opts)
                .await
                .map_err(|e| client_error(&keys_url, &e))?;
            parse_oidc_keys(&keys, m)
        }
        DocType::OAuthS2SV1 | DocType::Unknown => parse_v1_json(&content, require_issuing_endpoint),
    }
}

/// The signing keys of a metadata URL, as `OnlineCertificateProvider.FetchCertsHelper` reads them for a
/// periodic refresh: no endpoint or service-name requirements, nothing but certificates and keys.
pub async fn fetch_signing_keys(
    url: &str,
    opts: &FetchOptions,
) -> Result<(Vec<String>, Vec<RsaKeyRec>), MetadataError> {
    let ty = decide(url).map_err(MetadataError::Parser)?;
    let content = get(url, opts).await.map_err(|e| client_error(url, &e))?;
    let m = match ty {
        DocType::WsFed => parse_wsfed(&content)?,
        DocType::OpenIdConnect => {
            let doc: OidcDoc = document(&content)?;
            let Some(keys_url) = non_empty(&doc.jwks_uri).map(|s| s.trim().to_owned()) else {
                return parser(E_NO_KEY);
            };
            let keys = get(&keys_url, opts)
                .await
                .map_err(|e| client_error(&keys_url, &e))?;
            parse_oidc_keys(&keys, AuthMetadata::default())?
        }
        DocType::OAuthS2SV1 | DocType::Unknown => parse_v1_json(&content, false)?,
    };
    Ok((m.certificates, m.rsa_keys))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_type_is_decided_by_the_url() {
        assert_eq!(
            decide("https://x/FederationMetadata/2007-06/FederationMetadata.xml"),
            Ok(DocType::WsFed)
        );
        assert_eq!(decide("https://x/metadata/json/1"), Ok(DocType::OAuthS2SV1));
        assert_eq!(
            decide("https://x/.well-known/openid-configuration"),
            Ok(DocType::OpenIdConnect)
        );
        assert_eq!(decide("https://x/other"), Ok(DocType::Unknown));
        assert!(decide("").is_err());
    }

    #[test]
    fn oidc_realm_is_the_first_segment_only_when_it_is_a_guid() {
        let doc = |iss: &str| {
            format!(
                r#"{{"issuer":"{iss}","token_endpoint":"https://x/t","authorization_endpoint":"https://x/a","jwks_uri":"https://x/k"}}"#
            )
        };
        let m = parse_oidc(
            &doc("https://sts.windows.net/72f988bf-86f1-41af-91ab-2d7cd011db47/"),
            true,
        )
        .unwrap();
        assert_eq!(
            m.service_name,
            "https://sts.windows.net/72f988bf-86f1-41af-91ab-2d7cd011db47/"
        );
        assert_eq!(
            m.realm.as_deref(),
            Some("72f988bf-86f1-41af-91ab-2d7cd011db47")
        );
        let m = parse_oidc(&doc("https://auth.example.com/application/o/exmail/"), true).unwrap();
        assert_eq!(m.realm, None);
        assert_eq!(m.keys_endpoint.as_deref(), Some("https://x/k"));
        assert_eq!(
            parse_oidc(&doc("not a url"), true),
            Err(MetadataError::Parser(E_NO_SERVICE.into()))
        );
        assert_eq!(
            parse_oidc("{}", true),
            Err(MetadataError::Parser(E_NO_ISSUING.into()))
        );
        assert_eq!(
            parse_oidc("", true),
            Err(MetadataError::Parser(E_EMPTY.into()))
        );
        assert_eq!(
            parse_oidc("[1", true),
            Err(MetadataError::Parser(E_PARSE.into()))
        );
    }

    #[test]
    fn jwks_keys_are_certificates_or_bare_rsa_keys_of_use_sig() {
        let m = AuthMetadata::default();
        let jwks = r#"{"keys":[{"kty":"RSA","use":"sig","kid":"k1","n":"AQAB","e":"AQAB"},{"kty":"RSA","use":"enc","n":"x","e":"y"},{"kty":"RSA","use":"sig","x5c":["MIIB"],"n":"a","e":"b"}]}"#;
        let m = parse_oidc_keys(jwks, m).unwrap();
        assert_eq!(m.certificates, vec!["MIIB".to_owned()]);
        assert_eq!(m.rsa_keys.len(), 2);
        assert_eq!(m.rsa_keys[0].kid, "k1");
        assert_eq!(
            parse_oidc_keys(r#"{"keys":[{"use":"enc"}]}"#, AuthMetadata::default()),
            Err(MetadataError::Parser(E_NO_KEY.into()))
        );
        assert_eq!(
            parse_oidc_keys("{}", AuthMetadata::default()),
            Err(MetadataError::Parser(E_NO_KEY.into()))
        );
    }

    #[test]
    fn federation_metadata_gives_the_signing_certificates_and_fixed_endpoints() {
        let xml = r#"<?xml version="1.0"?><EntityDescriptor xmlns="urn:oasis:names:tc:SAML:2.0:metadata" entityID="http://adfs.contoso.com/adfs/services/trust">
          <RoleDescriptor xmlns:fed="http://docs.oasis-open.org/wsfed/federation/200706" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="fed:SecurityTokenServiceType">
            <KeyDescriptor use="encryption"><KeyInfo xmlns="http://www.w3.org/2000/09/xmldsig#"><X509Data><X509Certificate>ENC</X509Certificate></X509Data></KeyInfo></KeyDescriptor>
            <KeyDescriptor use="signing"><KeyInfo xmlns="http://www.w3.org/2000/09/xmldsig#"><X509Data><X509Certificate>
              MIIC
              AAAA</X509Certificate></X509Data></KeyInfo></KeyDescriptor>
          </RoleDescriptor></EntityDescriptor>"#;
        let mut m = parse_wsfed(xml).unwrap();
        assert_eq!(
            m.service_name,
            "http://adfs.contoso.com/adfs/services/trust"
        );
        assert_eq!(m.realm, None);
        assert_eq!(m.certificates, vec!["MIICAAAA".to_owned()]);
        set_endpoints_if_wsfed(
            &mut m,
            "ADFS",
            "https://adfs.contoso.com/FederationMetadata/2007-06/FederationMetadata.xml",
        );
        assert_eq!(
            m.authorization_endpoint.as_deref(),
            Some("https://adfs.contoso.com/adfs/oauth2/authorize")
        );
        assert_eq!(
            m.issuing_endpoint.as_deref(),
            Some("https://adfs.contoso.com/adfs/oauth2/token")
        );
        assert!(parse_wsfed("<a/>").is_err());
        assert!(parse_wsfed("<a><b></a>").is_err());
    }

    #[test]
    fn v1_json_requires_a_signing_key_and_optionally_the_issuing_endpoint() {
        let doc = r#"{"issuer":"00000001@5d8e","endpoints":[{"protocol":"OAuth2","usage":"issuance","location":"https://acs/t"}],"keys":[{"usage":"signing","keyvalue":{"type":"x509Certificate","value":"MIIB"}}]}"#;
        let m = parse_v1_json(doc, true).unwrap();
        assert_eq!(
            (m.service_name.as_str(), m.realm.as_deref()),
            ("00000001", Some("5d8e"))
        );
        assert_eq!(m.issuing_endpoint.as_deref(), Some("https://acs/t"));
        let no_ep = doc.replace("issuance", "other");
        assert_eq!(
            parse_v1_json(&no_ep, true),
            Err(MetadataError::Parser(E_NO_ISSUING.into()))
        );
        assert!(parse_v1_json(&no_ep, false).is_ok());
        assert_eq!(
            parse_v1_json(r#"{"issuer":"a@b"}"#, false),
            Err(MetadataError::Parser(E_NO_KEY.into()))
        );
        assert_eq!(
            parse_v1_json(r#"{"keys":[]}"#, false),
            Err(MetadataError::Parser(E_NO_SERVICE.into()))
        );
    }
}
