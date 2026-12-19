//! The SAML 1.1 / 2.0 assertion of an AD FS sign-in response (`wresult`): where it sits in the WS-Trust response, and
//! its conditions and claims, read from the canonical bytes of the signed assertion ([`crate::xmlsig::Verified`]).
//!
//! Exchange gets this from WIF (`Saml11SecurityTokenHandler`, `Saml2SecurityTokenHandler`, decompiled from
//! `Microsoft.IdentityModel` 3.5): `MaxClockSkew` 5 minutes, `AudienceRestriction.AudienceMode` `Always`, the claim type of a
//! SAML 1.1 attribute `AttributeNamespace + "/" + AttributeName` (no second slash), of a SAML 2.0 attribute its `Name`.
//! The texts of the errors are WIF's (they end up in the `X-AdfsError` header).

use crate::xmlsig::{Doc, XmlError};
use chrono::DateTime;

const NS_TRUST_FEB2005: &str = "http://schemas.xmlsoap.org/ws/2005/02/trust";
const NS_TRUST_13: &str = "http://docs.oasis-open.org/ws-sx/ws-trust/200512";
pub const NS_SAML1: &str = "urn:oasis:names:tc:SAML:1.0:assertion";
pub const NS_SAML2: &str = "urn:oasis:names:tc:SAML:2.0:assertion";
/// `SecurityTokenHandlerConfiguration.DefaultMaxClockSkew`.
pub const MAX_CLOCK_SKEW: i64 = 300;

fn err<T>(s: impl Into<String>) -> Result<T, XmlError> {
    Err(XmlError(s.into()))
}

/// Finds the assertion in the `wresult` document: `RequestSecurityTokenResponse` (optionally inside a
/// `RequestSecurityTokenResponseCollection`) / `RequestedSecurityToken` / `Assertion`, and nowhere else.
/// Returns the assertion's node and its ID.
pub fn find_assertion(doc: &Doc) -> Result<(usize, String), XmlError> {
    let root = doc.root();
    let n = doc.node(root);
    if n.ns != NS_TRUST_13 && n.ns != NS_TRUST_FEB2005 {
        return err("ID5004: Could not recognize response from STS: the WS-Trust namespace is not supported.");
    }
    let rstr = match n.local.as_str() {
        "RequestSecurityTokenResponse" => root,
        "RequestSecurityTokenResponseCollection" => {
            let v = doc.named(root, &n.ns, "RequestSecurityTokenResponse");
            let [one] = v[..] else { return err("ID1052: Could not recognize response from STS.") };
            one
        }
        _ => return err("ID1052: Could not recognize response from STS."),
    };
    let ns = doc.node(rstr).ns.clone();
    let rst = doc.named(rstr, &ns, "RequestedSecurityToken");
    let [rst] = rst[..] else { return err("ID4243: no security token was found in the response.") };
    let kids = doc.elems(rst);
    let [token] = kids[..] else { return err("ID3158: The WS-Trust message has an empty 'RequestedSecurityToken'. The element must contain a valid SecurityToken as its child element.") };
    let t = doc.node(token);
    if t.local == "EncryptedAssertion" || t.local == "EncryptedData" {
        return err("ID1044: encrypted assertions are not supported by this server");
    }
    let id_attr = match (t.ns.as_str(), t.local.as_str()) {
        (NS_SAML1, "Assertion") => "AssertionID",
        (NS_SAML2, "Assertion") => "ID",
        _ => return err("ID4014: A SecurityTokenHandler is not registered to read the security token."),
    };
    // Exactly one assertion in the whole document: a second one is a wrapping attempt.
    let assertions = doc.all().filter(|&i| matches!(doc.node(i).ns.as_str(), NS_SAML1 | NS_SAML2) && doc.node(i).local.contains("Assertion")).count();
    if assertions != 1 {
        return err("the response contains more than one assertion");
    }
    let Some(id) = doc.attr(token, id_attr).filter(|s| !s.is_empty()) else { return err("the assertion has no ID") };
    Ok((token, id.to_owned()))
}

/// What the validated assertion says.
#[derive(Debug)]
pub struct Token {
    pub claims: Vec<(String, String)>,
    /// `Conditions@NotOnOrAfter` (Unix seconds).
    pub not_on_or_after: Option<i64>,
}

fn time(s: &str) -> Result<i64, XmlError> {
    DateTime::parse_from_rfc3339(s.trim()).map(|t| t.timestamp()).map_err(|_| XmlError(format!("invalid date and time '{s}'")))
}

fn show(t: i64) -> String {
    DateTime::from_timestamp(t, 0).map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string()).unwrap_or_default()
}

/// `Uri.Equals` of the audiences as WIF compares them: the part up to the path (no query, no fragment); scheme and host
/// compare case-insensitively, the path exactly.
fn audience_key(a: &str) -> String {
    let a = a.trim();
    let a = a.split(['?', '#']).next().unwrap_or(a);
    match a.split_once("://") {
        Some((scheme, rest)) => {
            let (auth, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
            format!("{}://{}{}", scheme.to_ascii_lowercase(), auth.to_ascii_lowercase(), path)
        }
        None => a.to_owned(),
    }
}

/// Validates the conditions of the assertion (WIF `ValidateConditions`) and reads its claims.
/// `canonical`: the verified canonical bytes; `audiences`: the configured `AdfsAudienceUris`; `now`: Unix seconds.
pub fn read_and_validate(canonical: &[u8], audiences: &[String], now: i64) -> Result<Token, XmlError> {
    let doc = Doc::parse(canonical)?;
    let a = doc.root();
    let n = doc.node(a);
    let saml2 = match (n.ns.as_str(), n.local.as_str()) {
        (NS_SAML1, "Assertion") => false,
        (NS_SAML2, "Assertion") => true,
        _ => return err("not an assertion"),
    };
    let ns = n.ns.clone();
    if saml2 {
        if doc.attr(a, "Version") != Some("2.0") {
            return err("ID4100: the assertion Version must be 2.0");
        }
    } else if doc.attr(a, "MajorVersion") != Some("1") || doc.attr(a, "MinorVersion") != Some("1") {
        return err("ID4100: the assertion version must be 1.1");
    }
    time(doc.attr(a, "IssueInstant").ok_or_else(|| XmlError("the assertion has no IssueInstant".into()))?)?;
    // Conditions
    let cond = doc.named(a, &ns, "Conditions");
    if cond.len() > 1 {
        return err("more than one Conditions element");
    }
    let (mut nb, mut na) = (None, None);
    let mut restrictions: Vec<Vec<String>> = Vec::new();
    if let Some(&c) = cond.first() {
        nb = doc.attr(c, "NotBefore").map(time).transpose()?;
        na = doc.attr(c, "NotOnOrAfter").map(time).transpose()?;
        for k in doc.elems(c) {
            let kn = doc.node(k);
            if kn.ns != ns {
                return err("unsupported condition");
            }
            match (saml2, kn.local.as_str()) {
                (false, "AudienceRestrictionCondition") | (true, "AudienceRestriction") => {
                    restrictions.push(doc.named(k, &ns, "Audience").into_iter().map(|x| doc.text(x)).collect());
                }
                (false, "DoNotCacheCondition") => {}
                (true, "OneTimeUse") => return err("ID4149: OneTimeUse conditions are not supported"),
                (true, "ProxyRestriction") => return err("ID4150: ProxyRestriction conditions are not supported"),
                _ => return err("unsupported condition"),
            }
        }
    }
    // WIF: ValidateConditions.
    if let Some(nb) = nb
        && now + MAX_CLOCK_SKEW < nb
    {
        let (id, what) = if saml2 { ("ID4147", "Saml2SecurityToken is rejected because the SAML2:Assertion's") } else { ("ID4222", "SamlSecurityToken is rejected because the SamlAssertion.") };
        return err(format!("{id}: The {what} NotBefore condition is not satisfied. NotBefore: '{}' Current time: '{}'", show(nb), show(now)));
    }
    if let Some(na) = na
        && now - MAX_CLOCK_SKEW >= na
    {
        let (id, what) = if saml2 { ("ID4148", "Saml2SecurityToken is rejected because the SAML2:Assertion's") } else { ("ID4223", "SamlSecurityToken is rejected because the SamlAssertion.") };
        return err(format!("{id}: The {what} NotOnOrAfter condition is not satisfied. NotOnOrAfter: '{}' Current time: '{}'", show(na), show(now)));
    }
    if audiences.is_empty() {
        return err("ID1032: At least one 'audienceUri' must be specified.");
    }
    if restrictions.is_empty() {
        return err("ID1035: The SAML Assertion did not contain any AudienceRestrictionConditions.");
    }
    let allowed: Vec<String> = audiences.iter().map(|x| audience_key(x)).collect();
    for r in &restrictions {
        if r.is_empty() {
            return err("ID1036: The SAML Assertion contains a malformed AudienceRestrictionCondition which contains no Audience.");
        }
        if !r.iter().any(|x| allowed.contains(&audience_key(x))) {
            return err(format!("ID1038: The AudienceRestrictionCondition was not valid because the specified Audience is not present in AudienceUris. Audience: '{}'", r[0]));
        }
    }
    // SAML 2.0: the SubjectConfirmationData checks WIF makes by default.
    if saml2 {
        for s in doc.named(a, &ns, "Subject") {
            if let Some(&sc) = doc.named(s, &ns, "SubjectConfirmation").first()
                && let Some(&d) = doc.named(sc, &ns, "SubjectConfirmationData").first()
            {
                for (attr, id) in [("Address", "ID4153"), ("InResponseTo", "ID4154"), ("Recipient", "ID4157")] {
                    if doc.attr(d, attr).is_some() {
                        return err(format!("{id}: the SubjectConfirmationData specifies '{attr}', which is not supported"));
                    }
                }
                if let Some(t) = doc.attr(d, "NotBefore").map(time).transpose()?
                    && now + MAX_CLOCK_SKEW < t
                {
                    return err("ID4176: the SubjectConfirmationData is not yet valid");
                }
                if let Some(t) = doc.attr(d, "NotOnOrAfter").map(time).transpose()?
                    && now - MAX_CLOCK_SKEW >= t
                {
                    return err("ID4177: the SubjectConfirmationData has expired");
                }
            }
        }
    }
    // Claims.
    let mut claims = Vec::new();
    let mut statements = 0;
    for st in doc.elems(a) {
        let sn = doc.node(st);
        if sn.ns != ns || !sn.local.ends_with("Statement") {
            continue;
        }
        statements += 1;
        if sn.local != "AttributeStatement" {
            continue;
        }
        for at in doc.named(st, &ns, "Attribute") {
            let ty = if saml2 {
                doc.attr(at, "Name").unwrap_or_default().to_owned()
            } else {
                let name = doc.attr(at, "AttributeName").unwrap_or_default();
                let space = doc.attr(at, "AttributeNamespace").unwrap_or_default();
                if space.is_empty() {
                    name.to_owned()
                } else if space.ends_with('/') {
                    format!("{space}{name}")
                } else {
                    format!("{space}/{name}")
                }
            };
            if ty.is_empty() {
                return err("an attribute has no name");
            }
            for v in doc.named(at, &ns, "AttributeValue") {
                claims.push((ty.clone(), doc.text(v)));
            }
        }
    }
    if !saml2 && statements == 0 {
        return err("ID4101: the SAML 1.1 assertion has no statements");
    }
    Ok(Token { claims, not_on_or_after: na })
}

/// `Assertion@IssueInstant` of the canonical assertion (Exchange checks its age before the conditions).
pub fn issue_instant(canonical: &[u8]) -> Result<i64, XmlError> {
    let doc = Doc::parse(canonical)?;
    time(doc.attr(doc.root(), "IssueInstant").ok_or_else(|| XmlError("the assertion has no IssueInstant".into()))?)
}
