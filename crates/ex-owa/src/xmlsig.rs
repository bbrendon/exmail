//! A small, strict XML reader, Exclusive XML Canonicalization (`xml-exc-c14n#`, no comments) and the verification of an
//! enveloped XML-DSig signature, for the SAML assertions of the AD FS sign-in ([`crate::adfs`]).
//!
//! Exchange gets this from WIF (`Microsoft.IdentityModel`: `SignedXml`, `EnvelopedSignatureReader`,
//! `ConfigurationBasedIssuerNameRegistry`); the rules here are WIF's, tightened where a verifier that reads attacker
//! controlled XML must be strict:
//!
//! * no DOCTYPE, no processing instructions, no entities besides the five predefined ones and character references
//!   (so no external entities and no entity expansion), bounded input size, depth, element and attribute counts;
//! * the key comes only from an `X509Certificate` in the signature's `KeyInfo` whose SHA-1 thumbprint is configured;
//!   a `KeyValue` is never used and a certificate is never trusted for being in the message;
//! * exactly one `Reference`, whose `URI` is `#` + the ID of the assertion the signature is a direct child of; only the
//!   enveloped-signature and exclusive canonicalization transforms; IDs are unique in the document;
//! * the signature of `SignedInfo` is checked before the assertion is canonicalized and digested, so a message that no
//!   trusted key signed costs little more than reading it;
//! * the caller reads the claims from the canonical bytes that were digested ([`Verified::canonical`]), never from the
//!   original tree, so what is read is exactly what was signed.

use aws_lc_rs::{digest, signature};
use base64::Engine as _;
use std::collections::BTreeMap;
use std::sync::Arc;

pub const NS_DSIG: &str = "http://www.w3.org/2000/09/xmldsig#";
const NS_XML: &str = "http://www.w3.org/XML/1998/namespace";
const ALG_EXC_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";
const ALG_ENVELOPED: &str = "http://www.w3.org/2000/09/xmldsig#enveloped-signature";
const NS_EXC_C14N: &str = "http://www.w3.org/2001/10/xml-exc-c14n#";

const MAX_DEPTH: usize = 64;
const MAX_NODES: usize = 20_000;
const MAX_ATTRS: usize = 64;
/// Most namespace bindings in scope at one element (a response has a dozen): the scope is copied for every element that
/// declares one, and 20 000 elements with thousands of bindings in scope cost seconds of CPU.
const MAX_NS_SCOPE: usize = 128;
/// Most prefixes in an `InclusiveNamespaces PrefixList` (AD FS sends none, others a handful): every one is looked up again
/// for every element that is canonicalized.
const MAX_PREFIX_LIST: usize = 32;

/// What is wrong with the XML or the signature; the text goes to the `X-AdfsError` header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlError(pub String);

fn err<T>(s: impl Into<String>) -> Result<T, XmlError> {
    Err(XmlError(s.into()))
}

#[derive(Debug, Clone)]
pub struct Attr {
    pub prefix: String,
    pub local: String,
    pub ns: String,
    pub value: String,
}

#[derive(Debug, Clone)]
enum Child {
    Elem(usize),
    Text(String),
}

#[derive(Debug, Clone)]
pub struct Node {
    pub prefix: String,
    pub local: String,
    pub ns: String,
    pub attrs: Vec<Attr>,
    /// The namespace bindings in scope at this element (own declarations included; `xml` is bound).
    scope: Scope,
    children: Vec<Child>,
}

#[derive(Debug)]
pub struct Doc {
    nodes: Vec<Node>,
    root: usize,
}

type Scope = Arc<BTreeMap<String, String>>;

fn split_qname(q: &str) -> Result<(&str, &str), XmlError> {
    match q.split_once(':') {
        None if !q.is_empty() => Ok(("", q)),
        Some((p, l)) if !p.is_empty() && !l.is_empty() && !l.contains(':') => Ok((p, l)),
        _ => err(format!("invalid name '{q}'")),
    }
}

impl Doc {
    /// Parses `input` (UTF-8). Rejects anything the signature code does not need or cannot handle safely.
    pub fn parse(input: &[u8]) -> Result<Doc, XmlError> {
        use quick_xml::{Reader, events::Event};
        let text = std::str::from_utf8(input).map_err(|_| XmlError("the XML is not valid UTF-8".into()))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut reader = Reader::from_str(text);
        let mut nodes: Vec<Node> = Vec::new();
        let mut stack: Vec<(usize, Scope)> = Vec::new();
        let mut root: Option<usize> = None;
        let xml_scope: Scope = Arc::new(BTreeMap::from([("xml".to_owned(), NS_XML.to_owned())]));

        // Opens an element from a start tag; `empty`: it is closed at once.
        let open = |e: &quick_xml::events::BytesStart<'_>, nodes: &mut Vec<Node>, stack: &mut Vec<(usize, Scope)>, root: &mut Option<usize>| -> Result<usize, XmlError> {
            if nodes.len() >= MAX_NODES {
                return err("the XML has too many elements");
            }
            if stack.len() >= MAX_DEPTH {
                return err("the XML is nested too deeply");
            }
            if stack.is_empty() && root.is_some() {
                return err("more than one root element");
            }
            let qname = e.name().as_ref().to_owned();
            let (prefix, local) = split_qname(&qname)?;
            let mut decls: Vec<(String, String)> = Vec::new();
            let mut raw_attrs: Vec<(String, String)> = Vec::new();
            for a in e.attributes() {
                let a = a.map_err(|e| XmlError(format!("invalid attribute: {e}")))?;
                if raw_attrs.len() + decls.len() >= MAX_ATTRS {
                    return err("too many attributes");
                }
                let key = a.key.as_ref().to_owned();
                let val = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|e| XmlError(format!("invalid attribute value: {e}")))?.into_owned();
                if key == "xmlns" {
                    decls.push((String::new(), val));
                } else if let Some(p) = key.strip_prefix("xmlns:") {
                    if p.is_empty() || p == "xmlns" || val.is_empty() || (p == "xml") != (val == NS_XML) {
                        return err("invalid namespace declaration");
                    }
                    if p != "xml" {
                        decls.push((p.to_owned(), val));
                    }
                } else {
                    raw_attrs.push((key, val));
                }
            }
            let parent_scope = stack.last().map(|(_, s)| s.clone()).unwrap_or_else(|| xml_scope.clone());
            let scope: Scope = if decls.is_empty() {
                parent_scope
            } else {
                let mut m = (*parent_scope).clone();
                for (p, u) in &decls {
                    m.insert(p.clone(), u.clone());
                }
                if m.len() > MAX_NS_SCOPE {
                    return err("too many namespace declarations in scope");
                }
                Arc::new(m)
            };
            let ns = if prefix.is_empty() { scope.get("").cloned().unwrap_or_default() } else { scope.get(prefix).cloned().ok_or_else(|| XmlError(format!("unbound namespace prefix '{prefix}'")))? };
            let mut attrs = Vec::new();
            for (k, v) in raw_attrs {
                let (ap, al) = split_qname(&k)?;
                let ans = if ap.is_empty() { String::new() } else { scope.get(ap).cloned().ok_or_else(|| XmlError(format!("unbound namespace prefix '{ap}'")))? };
                if attrs.iter().any(|x: &Attr| x.ns == ans && x.local == al) {
                    return err("duplicate attribute");
                }
                attrs.push(Attr { prefix: ap.to_owned(), local: al.to_owned(), ns: ans, value: v });
            }
            let id = nodes.len();
            nodes.push(Node { prefix: prefix.to_owned(), local: local.to_owned(), ns, attrs, scope: scope.clone(), children: Vec::new() });
            if let Some((p, _)) = stack.last() {
                nodes[*p].children.push(Child::Elem(id));
            } else {
                *root = Some(id);
            }
            stack.push((id, scope));
            Ok(id)
        };

        loop {
            match reader.read_event().map_err(|e| XmlError(format!("malformed XML: {e}")))? {
                Event::Start(e) => {
                    open(&e, &mut nodes, &mut stack, &mut root)?;
                }
                Event::Empty(e) => {
                    open(&e, &mut nodes, &mut stack, &mut root)?;
                    stack.pop();
                }
                Event::End(_) => {
                    if stack.pop().is_none() {
                        return err("unbalanced end tag");
                    }
                }
                Event::Text(t) => push_text(&mut nodes, &stack, &t.xml10_content())?,
                Event::CData(t) => push_text(&mut nodes, &stack, &t.xml10_content())?,
                Event::GeneralRef(r) => {
                    let mut buf = String::new();
                    if r.is_char_ref() {
                        match r.resolve_char_ref() {
                            Ok(Some(c)) => buf.push(c),
                            _ => return err("invalid character reference"),
                        }
                    } else {
                        match &*r {
                            "lt" => buf.push('<'),
                            "gt" => buf.push('>'),
                            "amp" => buf.push('&'),
                            "quot" => buf.push('"'),
                            "apos" => buf.push('\''),
                            other => return err(format!("entity '&{other};' is not allowed")),
                        }
                    }
                    push_text(&mut nodes, &stack, &buf)?;
                }
                Event::Comment(_) => {}
                Event::Decl(_) => {}
                Event::DocType(_) => return err("a DOCTYPE is not allowed"),
                Event::PI(_) => return err("processing instructions are not allowed"),
                Event::Eof => break,
            }
        }
        if !stack.is_empty() {
            return err("unexpected end of the XML");
        }
        let root = root.ok_or_else(|| XmlError("the XML is empty".into()))?;
        Ok(Doc { nodes, root })
    }

    pub fn root(&self) -> usize {
        self.root
    }
    pub fn node(&self, i: usize) -> &Node {
        &self.nodes[i]
    }
    /// The element children of `i`.
    pub fn elems(&self, i: usize) -> Vec<usize> {
        self.nodes[i].children.iter().filter_map(|c| if let Child::Elem(e) = c { Some(*e) } else { None }).collect()
    }
    /// The element children of `i` named `{ns}local`.
    pub fn named(&self, i: usize, ns: &str, local: &str) -> Vec<usize> {
        self.elems(i).into_iter().filter(|&c| self.nodes[c].ns == ns && self.nodes[c].local == local).collect()
    }
    /// The concatenated text of `i` (direct text children only).
    pub fn text(&self, i: usize) -> String {
        self.nodes[i].children.iter().filter_map(|c| if let Child::Text(t) = c { Some(t.as_str()) } else { None }).collect()
    }
    pub fn attr(&self, i: usize, local: &str) -> Option<&str> {
        self.nodes[i].attrs.iter().find(|a| a.ns.is_empty() && a.local == local).map(|a| a.value.as_str())
    }
    /// Every element of the document in document order.
    pub fn all(&self) -> impl Iterator<Item = usize> + '_ {
        0..self.nodes.len()
    }

    /// Exclusive canonical XML (without comments) of the subtree at `i`, leaving out the subtree `skip`
    /// (the enveloped-signature transform). `inclusive`: the `InclusiveNamespaces PrefixList`.
    pub fn c14n(&self, i: usize, skip: Option<usize>, inclusive: &[String]) -> Vec<u8> {
        let mut out = Vec::new();
        self.write_elem(i, skip, inclusive, &BTreeMap::new(), &mut out);
        out
    }

    fn write_elem(&self, i: usize, skip: Option<usize>, inclusive: &[String], rendered_in: &BTreeMap<String, String>, out: &mut Vec<u8>) {
        let n = &self.nodes[i];
        let scope = &*n.scope;
        // Visibly utilized prefixes: the element's own and those of its namespaced attributes, plus the inclusive list.
        let mut used: Vec<String> = vec![n.prefix.clone()];
        for a in &n.attrs {
            if !a.prefix.is_empty() && a.prefix != "xml" {
                used.push(a.prefix.clone());
            }
        }
        for p in inclusive {
            let p = if p == "#default" { String::new() } else { p.clone() };
            if scope.contains_key(&p) {
                used.push(p);
            }
        }
        used.sort();
        used.dedup();
        // `xml` is always bound and never rendered.
        used.retain(|p| p != "xml");
        // Copied only for an element that declares something: most declare nothing.
        let mut rendered = std::borrow::Cow::Borrowed(rendered_in);
        let mut decls: Vec<(String, String)> = Vec::new();
        for p in used {
            let uri = scope.get(&p).cloned().unwrap_or_default();
            if p.is_empty() && uri.is_empty() {
                if rendered.get("").is_some_and(|u| !u.is_empty()) {
                    decls.push((String::new(), String::new()));
                    rendered.to_mut().insert(String::new(), String::new());
                }
            } else if rendered.get(&p) != Some(&uri) {
                decls.push((p.clone(), uri.clone()));
                rendered.to_mut().insert(p, uri);
            }
        }
        out.push(b'<');
        qname(out, &n.prefix, &n.local);
        for (p, u) in &decls {
            out.extend_from_slice(b" xmlns");
            if !p.is_empty() {
                out.push(b':');
                out.extend_from_slice(p.as_bytes());
            }
            out.extend_from_slice(b"=\"");
            escape_attr(out, u);
            out.push(b'"');
        }
        let mut attrs: Vec<&Attr> = n.attrs.iter().collect();
        attrs.sort_by(|a, b| (&a.ns, &a.local).cmp(&(&b.ns, &b.local)));
        for a in attrs {
            out.push(b' ');
            qname(out, &a.prefix, &a.local);
            out.extend_from_slice(b"=\"");
            escape_attr(out, &a.value);
            out.push(b'"');
        }
        out.push(b'>');
        for c in &n.children {
            match c {
                Child::Text(t) => escape_text(out, t),
                Child::Elem(e) if Some(*e) == skip => {}
                Child::Elem(e) => self.write_elem(*e, skip, inclusive, &rendered, out),
            }
        }
        out.extend_from_slice(b"</");
        qname(out, &n.prefix, &n.local);
        out.push(b'>');
    }
}

fn push_text(nodes: &mut [Node], stack: &[(usize, Scope)], t: &str) -> Result<(), XmlError> {
    let Some((top, _)) = stack.last() else {
        return if t.trim().is_empty() { Ok(()) } else { err("text outside the root element") };
    };
    if t.is_empty() {
        return Ok(());
    }
    if let Some(Child::Text(s)) = nodes[*top].children.last_mut() {
        s.push_str(t);
    } else {
        nodes[*top].children.push(Child::Text(t.to_owned()));
    }
    Ok(())
}

fn qname(out: &mut Vec<u8>, prefix: &str, local: &str) {
    if !prefix.is_empty() {
        out.extend_from_slice(prefix.as_bytes());
        out.push(b':');
    }
    out.extend_from_slice(local.as_bytes());
}

fn escape_text(out: &mut Vec<u8>, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.extend_from_slice(b"&amp;"),
            '<' => out.extend_from_slice(b"&lt;"),
            '>' => out.extend_from_slice(b"&gt;"),
            '\r' => out.extend_from_slice(b"&#xD;"),
            c => {
                let mut b = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            }
        }
    }
}

fn escape_attr(out: &mut Vec<u8>, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.extend_from_slice(b"&amp;"),
            '<' => out.extend_from_slice(b"&lt;"),
            '"' => out.extend_from_slice(b"&quot;"),
            '\t' => out.extend_from_slice(b"&#x9;"),
            '\n' => out.extend_from_slice(b"&#xA;"),
            '\r' => out.extend_from_slice(b"&#xD;"),
            c => {
                let mut b = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            }
        }
    }
}

/// Lower-case hex.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02X}")).collect()
}

/// A thumbprint as an administrator pastes it: the hex digits only, upper case.
pub fn normalize_thumbprint(s: &str) -> String {
    s.chars().filter(char::is_ascii_hexdigit).collect::<String>().to_ascii_uppercase()
}

/// What a successful verification yields.
#[derive(Debug)]
pub struct Verified {
    /// The canonical form of the signed element (the octets that were digested): read claims from these.
    pub canonical: Vec<u8>,
    /// SHA-1 thumbprint (upper-case hex) of the certificate that signed.
    pub thumbprint: String,
}

fn b64(s: &str) -> Result<Vec<u8>, XmlError> {
    let clean: String = s.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    base64::engine::general_purpose::STANDARD.decode(clean.as_bytes()).map_err(|_| XmlError("invalid base64 in the signature".into()))
}

fn exc_c14n_prefixes(doc: &Doc, method: usize) -> Result<Vec<String>, XmlError> {
    let mut list = Vec::new();
    for c in doc.elems(method) {
        let n = doc.node(c);
        if n.ns == NS_EXC_C14N && n.local == "InclusiveNamespaces" {
            if let Some(p) = doc.attr(c, "PrefixList") {
                list.extend(p.split_ascii_whitespace().take(MAX_PREFIX_LIST + 1).map(str::to_owned));
                if list.len() > MAX_PREFIX_LIST {
                    return err("too many prefixes in InclusiveNamespaces");
                }
            }
        } else {
            return err("unexpected element in a canonicalization method");
        }
    }
    Ok(list)
}

fn sig_alg(uri: &str) -> Option<&'static signature::RsaParameters> {
    Some(match uri {
        "http://www.w3.org/2001/04/xmldsig-more#rsa-sha256" => &signature::RSA_PKCS1_2048_8192_SHA256,
        // WIF accepts it and AD FS 2.0 signs with it by default; the key is pinned by thumbprint.
        "http://www.w3.org/2000/09/xmldsig#rsa-sha1" => &signature::RSA_PKCS1_2048_8192_SHA1_FOR_LEGACY_USE_ONLY,
        _ => return None,
    })
}

fn digest_alg(uri: &str) -> Option<&'static digest::Algorithm> {
    Some(match uri {
        "http://www.w3.org/2001/04/xmlenc#sha256" => &digest::SHA256,
        "http://www.w3.org/2000/09/xmldsig#sha1" => &digest::SHA1_FOR_LEGACY_USE_ONLY,
        _ => return None,
    })
}

/// Document-wide checks against signature wrapping: the ID attributes (`ID`, `Id`, `AssertionID`, `MessageID`, `id`)
/// are unique.
pub fn check_unique_ids(doc: &Doc) -> Result<(), XmlError> {
    let mut seen = std::collections::HashSet::new();
    for i in doc.all() {
        for a in &doc.node(i).attrs {
            if matches!(a.local.as_str(), "ID" | "Id" | "AssertionID" | "MessageID" | "id") && !seen.insert(a.value.clone()) {
                return err(format!("duplicate ID '{}' in the document", a.value));
            }
        }
    }
    Ok(())
}

/// Verifies the enveloped signature that is a direct child of `signed` (the element with the ID `id`).
/// `trusted`: the configured SHA-1 thumbprints of the token signing certificates. `now`: Unix seconds.
pub fn verify_enveloped(doc: &Doc, signed: usize, id: &str, trusted: &[String], now: i64) -> Result<Verified, XmlError> {
    let sigs = doc.named(signed, NS_DSIG, "Signature");
    let [sig] = sigs[..] else { return err("the assertion must contain exactly one signature") };
    let parts = doc.elems(sig);
    let find = |name: &str| -> Result<usize, XmlError> {
        let v: Vec<usize> = parts.iter().copied().filter(|&p| doc.node(p).ns == NS_DSIG && doc.node(p).local == name).collect();
        match v[..] {
            [one] => Ok(one),
            _ => err(format!("the signature must contain exactly one {name}")),
        }
    };
    let signed_info = find("SignedInfo")?;
    let sig_value = find("SignatureValue")?;
    let key_info = find("KeyInfo").ok();
    if parts.iter().any(|&p| doc.node(p).ns != NS_DSIG || !matches!(doc.node(p).local.as_str(), "SignedInfo" | "SignatureValue" | "KeyInfo")) {
        return err("unexpected element in the signature");
    }
    // SignedInfo
    let si = doc.elems(signed_info);
    let one = |name: &str| -> Result<usize, XmlError> {
        let v: Vec<usize> = si.iter().copied().filter(|&p| doc.node(p).ns == NS_DSIG && doc.node(p).local == name).collect();
        match v[..] {
            [x] => Ok(x),
            _ => err(format!("SignedInfo must contain exactly one {name}")),
        }
    };
    let cm = one("CanonicalizationMethod")?;
    if doc.attr(cm, "Algorithm") != Some(ALG_EXC_C14N) {
        return err("unsupported canonicalization method (only xml-exc-c14n# is accepted)");
    }
    let si_prefixes = exc_c14n_prefixes(doc, cm)?;
    let sm = one("SignatureMethod")?;
    let alg_uri = doc.attr(sm, "Algorithm").unwrap_or_default();
    let Some(alg) = sig_alg(alg_uri) else { return err(format!("unsupported signature algorithm '{alg_uri}'")) };
    let reference = one("Reference")?;
    if si.len() != 3 {
        return err("unexpected element in SignedInfo");
    }
    // Reference
    if doc.attr(reference, "URI") != Some(&format!("#{id}")) {
        return err("the signature does not reference the assertion");
    }
    let rf = doc.elems(reference);
    let mut transforms = None;
    let mut dm = None;
    let mut dv = None;
    for c in rf {
        let n = doc.node(c);
        if n.ns != NS_DSIG {
            return err("unexpected element in Reference");
        }
        let slot = match n.local.as_str() {
            "Transforms" => &mut transforms,
            "DigestMethod" => &mut dm,
            "DigestValue" => &mut dv,
            _ => return err("unexpected element in Reference"),
        };
        if slot.replace(c).is_some() {
            return err("duplicate element in Reference");
        }
    }
    let (Some(transforms), Some(dm), Some(dv)) = (transforms, dm, dv) else { return err("incomplete Reference") };
    let ts = doc.elems(transforms);
    let alg_of = |t: usize| -> Result<&str, XmlError> {
        let n = doc.node(t);
        if n.ns != NS_DSIG || n.local != "Transform" {
            return err("unexpected element in Transforms");
        }
        Ok(doc.attr(t, "Algorithm").unwrap_or_default())
    };
    if ts.len() != 2 || alg_of(ts[0])? != ALG_ENVELOPED || alg_of(ts[1])? != ALG_EXC_C14N {
        return err("the transforms must be the enveloped signature and exclusive canonicalization");
    }
    let ref_prefixes = exc_c14n_prefixes(doc, ts[1])?;
    let dig_uri = doc.attr(dm, "Algorithm").unwrap_or_default();
    let Some(dalg) = digest_alg(dig_uri) else { return err(format!("unsupported digest algorithm '{dig_uri}'")) };
    // The key: an X509Certificate of the KeyInfo whose thumbprint is configured.
    let Some(ki) = key_info else { return err("the signature has no KeyInfo; the signing certificate cannot be resolved") };
    let trusted: Vec<String> = trusted.iter().map(|t| normalize_thumbprint(t)).filter(|t| !t.is_empty()).collect();
    let mut certs: Vec<Vec<u8>> = Vec::new();
    for x in doc.named(ki, NS_DSIG, "X509Data") {
        for c in doc.named(x, NS_DSIG, "X509Certificate") {
            certs.push(b64(&doc.text(c))?);
        }
    }
    let mut key: Option<(Vec<u8>, String)> = None;
    for der in &certs {
        let tp = hex(digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, der).as_ref());
        if trusted.contains(&tp) {
            let (rest, cert) = x509_parser::parse_x509_certificate(der).map_err(|_| XmlError("the signing certificate cannot be parsed".into()))?;
            if !rest.is_empty() {
                return err("the signing certificate cannot be parsed");
            }
            if cert.tbs_certificate.subject_pki.algorithm.algorithm.to_id_string() != "1.2.840.113549.1.1.1" {
                return err("the signing certificate does not hold an RSA key");
            }
            let v = cert.validity();
            let t = x509_parser::time::ASN1Time::from_timestamp(now).map_err(|_| XmlError("invalid time".into()))?;
            if !v.is_valid_at(t) {
                return err("the signing certificate is not valid at this time");
            }
            key = Some((cert.tbs_certificate.subject_pki.subject_public_key.data.to_vec(), tp));
            break;
        }
    }
    let Some((pk, tp)) = key else {
        return err("the issuer of the security token was not recognized: its signing certificate is not one of the trusted signing certificates");
    };
    let signed_bytes = doc.c14n(signed_info, None, &si_prefixes);
    let sig_bytes = b64(&doc.text(sig_value))?;
    signature::UnparsedPublicKey::new(alg, &pk).verify(&signed_bytes, &sig_bytes).map_err(|_| XmlError("the signature verification failed".into()))?;
    // The assertion last: it is the large part, and up to here nothing of it was worked on for a sender without the key.
    let canonical = doc.c14n(signed, Some(sig), &ref_prefixes);
    let computed = digest::digest(dalg, &canonical);
    let claimed = b64(&doc.text(dv))?;
    if !constant_time_eq(computed.as_ref(), &claimed) {
        return err("the digest of the assertion does not match the signature (the assertion was altered)");
    }
    Ok(Verified { canonical, thumbprint: tp })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c14n(xml: &str) -> String {
        let d = Doc::parse(xml.as_bytes()).unwrap();
        String::from_utf8(d.c14n(d.root(), None, &[])).unwrap()
    }

    #[test]
    fn exclusive_c14n_of_the_spec_example() {
        // XML Exclusive Canonicalization 1.0, section 3.2 / Example 1 (apex = document element).
        let xml = r#"<n0:local xmlns:n0="foo:bar" xmlns:n3="ftp://example.org"><n1:elem2 xmlns:n1="http://example.net" xml:lang="en"><n3:stuff xmlns:n3="ftp://example.org"/></n1:elem2></n0:local>"#;
        assert_eq!(
            c14n(xml),
            r#"<n0:local xmlns:n0="foo:bar"><n1:elem2 xmlns:n1="http://example.net" xml:lang="en"><n3:stuff xmlns:n3="ftp://example.org"></n3:stuff></n1:elem2></n0:local>"#
        );
    }

    #[test]
    fn attributes_sorted_text_and_attribute_escaping() {
        // A literal tab in an attribute value is normalized to a space; a character reference stays and is re-escaped.
        let out = c14n("<a z=\"1\" b=\"x &amp; &lt;&#xA;&#9;\t\"  xmlns:p=\"u\" p:c=\"2\">1 &lt; 2 &gt; 0 &amp; <![CDATA[<x>]]>\r\n<!-- gone --></a>");
        assert_eq!(out, "<a xmlns:p=\"u\" b=\"x &amp; &lt;&#xA;&#x9; \" z=\"1\" p:c=\"2\">1 &lt; 2 &gt; 0 &amp; &lt;x&gt;\n</a>");
    }

    #[test]
    fn subtree_gets_the_namespaces_it_uses_and_default_namespace_is_undeclared_when_empty() {
        let d = Doc::parse(br#"<r xmlns="urn:d" xmlns:q="urn:q" xmlns:unused="urn:u"><c q:a="1"><e xmlns=""/></c></r>"#).unwrap();
        let c = d.elems(d.root())[0];
        assert_eq!(String::from_utf8(d.c14n(c, None, &[])).unwrap(), r#"<c xmlns="urn:d" xmlns:q="urn:q" q:a="1"><e xmlns=""></e></c>"#);
        assert_eq!(String::from_utf8(d.c14n(c, None, &["unused".into()])).unwrap(), r#"<c xmlns="urn:d" xmlns:q="urn:q" xmlns:unused="urn:u" q:a="1"><e xmlns=""></e></c>"#);
    }

    #[test]
    fn hostile_xml_is_refused() {
        for bad in [
            "<!DOCTYPE a [<!ENTITY x SYSTEM \"file:///etc/passwd\">]><a>&x;</a>",
            "<a>&custom;</a>",
            "<?xml version=\"1.0\"?><?pi data?><a/>",
            "<a><b></a>",
            "<a/><b/>",
            "<p:a/>",
            "<a x=\"1\" x=\"2\"/>",
            "text<a/>",
            "",
        ] {
            assert!(Doc::parse(bad.as_bytes()).is_err(), "{bad}");
        }
        let deep = format!("{}{}", "<a>".repeat(100), "</a>".repeat(100));
        assert!(Doc::parse(deep.as_bytes()).is_err());
        assert!(Doc::parse(b"<a>\xff</a>").is_err());
    }

    #[test]
    fn thumbprints_are_normalized() {
        assert_eq!(normalize_thumbprint("\u{200e}ab cd:EF"), "ABCDEF");
    }
}
