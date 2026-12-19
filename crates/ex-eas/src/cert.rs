//! ValidateCert: S/MIME certificate checking.
//!
//! Exchange hands the certificates to the Windows chain engine (trusted store = the machine's roots plus the
//! organisation's S/MIME CA) and maps `ChainValidityStatus` to the protocol codes. Here the chain is built
//! and checked with `x509-parser`; the trust anchors are the machine's CA bundle.

use crate::{Ctx, Reply, Res, take_root};
use base64::Engine;
use ex_wbxml::{Element, tags::validatecert as vc};
use std::sync::OnceLock;
use x509_parser::{
    certificate::X509Certificate,
    extensions::ParsedExtension,
    prelude::FromDer,
};

const MAX_CERTS: usize = 100;
const MAX_CHAIN_DEPTH: usize = 12;

fn validation_error() -> Reply {
    crate::status_only(vc::VALIDATE_CERT, vc::STATUS, 2)
}

/// The text of a certificate element as the base64 string Exchange reads from `InnerText`.
fn cert_text(el: &Element) -> String {
    match el.bytes() {
        Some(b) => match std::str::from_utf8(b) {
            Ok(s) if s.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=' | b'\r' | b'\n' | b' ')) => s.to_owned(),
            _ => base64::engine::general_purpose::STANDARD.encode(b),
        },
        None => el.as_str().unwrap_or("").to_owned(),
    }
}

fn anchors() -> &'static Vec<Vec<u8>> {
    static A: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    A.get_or_init(|| {
        let mut out = Vec::new();
        for path in ["/etc/ssl/certs/ca-certificates.crt", "/etc/pki/tls/certs/ca-bundle.crt"] {
            if let Ok(data) = std::fs::read(path) {
                for pem in x509_parser::pem::Pem::iter_from_buffer(&data).flatten() {
                    out.push(pem.contents);
                }
                break;
            }
        }
        out
    })
}

fn is_ca(c: &X509Certificate<'_>) -> bool {
    c.basic_constraints().ok().flatten().map(|b| b.value.ca).unwrap_or(false)
}

fn usage_ok(c: &X509Certificate<'_>) -> bool {
    match c.key_usage() {
        Ok(Some(ku)) => ku.value.digital_signature() || ku.value.non_repudiation(),
        _ => true,
    }
}

fn has_crl_dp(c: &X509Certificate<'_>) -> bool {
    c.extensions().iter().any(|e| matches!(e.parsed_extension(), ParsedExtension::CRLDistributionPoints(_)))
}

/// The protocol status of one end certificate.
fn chain_status(cert: X509Certificate<'_>, pool: &[Vec<u8>], check_crl: bool) -> u8 {
    if !usage_ok(&cert) {
        return 6;
    }
    let parsed_pool: Vec<X509Certificate<'_>> = pool.iter().filter_map(|d| X509Certificate::from_der(d).ok().map(|(_, c)| c)).collect();
    let parsed_anchors: Vec<X509Certificate<'_>> = anchors().iter().filter_map(|d| X509Certificate::from_der(d).ok().map(|(_, c)| c)).collect();

    let mut chain: Vec<&X509Certificate<'_>> = vec![&cert];
    let mut trusted = parsed_anchors.iter().any(|a| a.as_ref() == cert.as_ref());
    while !trusted {
        let cur = *chain.last().unwrap_or(&&cert);
        if chain.len() > MAX_CHAIN_DEPTH {
            return 5;
        }
        let self_issued = cur.subject().as_raw() == cur.issuer().as_raw();
        if self_issued {
            if cur.verify_signature(None).is_err() {
                return 3;
            }
            // A self-signed certificate that is not in the trusted store.
            return 4;
        }
        let find = |set: &'_ [X509Certificate<'_>]| -> Option<usize> {
            set.iter().position(|c| c.subject().as_raw() == cur.issuer().as_raw() && cur.verify_signature(Some(c.public_key())).is_ok())
        };
        if let Some(i) = find(&parsed_anchors) {
            chain.push(&parsed_anchors[i]);
            trusted = true;
        } else if let Some(i) = find(&parsed_pool) {
            if parsed_pool[i].as_ref() == cur.as_ref() {
                return 5;
            }
            chain.push(&parsed_pool[i]);
        } else if parsed_pool.iter().chain(parsed_anchors.iter()).any(|c| c.subject().as_raw() == cur.issuer().as_raw()) {
            // The issuer is there but did not sign this certificate.
            return 3;
        } else {
            // CERT_E_CHAINING: the chain cannot be completed.
            return 5;
        }
    }
    for (i, c) in chain.iter().enumerate() {
        if i > 0 && !is_ca(c) {
            return 11;
        }
        if !c.validity().is_valid() {
            return 7;
        }
        if let Some(parent) = chain.get(i + 1) {
            let (v, p) = (c.validity(), parent.validity());
            if v.not_before.timestamp() < p.not_before.timestamp() || v.not_after.timestamp() > p.not_after.timestamp() {
                return 8;
            }
        }
    }
    if check_crl {
        // TODO(live): Exchange asks the chain engine for revocation; no CRL is fetched here.
        return if has_crl_dp(&cert) { 14 } else { 16 };
    }
    1
}

pub async fn validate_cert(_ctx: &Ctx, body: Option<Element>) -> Res {
    let root = match take_root(body, vc::VALIDATE_CERT, validation_error) {
        Ok(r) => r,
        Err(res) => return res,
    };
    let (mut chain, mut certs, mut check_crl) = (Vec::new(), Vec::new(), false);
    // validatecert-request.xsd: every element once, Certificates required, each list holds Certificate elements
    // (at least one), CheckCrl is 0 or 1.
    let mut seen = Vec::new();
    for c in &root.children {
        if seen.contains(&c.tag) {
            return Ok(validation_error());
        }
        seen.push(c.tag);
        let list = if c.tag == vc::CERTIFICATE_CHAIN {
            &mut chain
        } else if c.tag == vc::CERTIFICATES {
            &mut certs
        } else if c.tag == vc::CHECK_CRL {
            if !matches!(c.as_str().map(str::trim), Some("0" | "1")) {
                return Ok(validation_error());
            }
            check_crl = c.as_str() == Some("1");
            continue;
        } else {
            return Ok(validation_error());
        };
        if c.children.is_empty() || c.children.iter().any(|cc| cc.tag != vc::CERTIFICATE) {
            return Ok(validation_error());
        }
        for cc in &c.children {
            list.push(cert_text(cc));
            if list.len() >= MAX_CERTS {
                return Ok(validation_error());
            }
        }
    }
    // (an empty request is no request: Status 1 and no answers)
    if !root.children.is_empty() && !seen.contains(&vc::CERTIFICATES) {
        return Ok(validation_error());
    }
    let dec = |s: &str| -> Option<Vec<u8>> {
        let t: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        base64::engine::general_purpose::STANDARD.decode(t).ok()
    };
    // Chain certificates that cannot be read are skipped (the original swallows the import failure).
    let pool: Vec<Vec<u8>> = chain.iter().filter_map(|c| dec(c)).collect();
    let mut out = Element::new(vc::VALIDATE_CERT).with(Element::text(vc::STATUS, 1));
    for c in &certs {
        // Live: a certificate that cannot be read (empty, not base64, not DER) fails the whole request with
        // Status 2 and no per-certificate answers.
        let Some(der) = dec(c) else { return Ok(validation_error()) };
        let Ok((_, cert)) = X509Certificate::from_der(&der) else { return Ok(validation_error()) };
        let status = chain_status(cert, &pool, check_crl);
        out.push(Element::new(vc::CERTIFICATE).with(Element::text(vc::STATUS, status)));
    }
    Ok(Reply::Xml(out))
}
