//! Sender ID / SPF evaluation of the purported responsible address, as `Microsoft.Exchange.SenderId`
//! (`SenderIdValidator`, `SpfParser`, `SpfMacro`, the `*SpfMechanism` classes) does it: RFC 4406 / RFC 4408 with the
//! limits of the original (10 DNS-based terms per record, 10 nested validations, 10 names for `ptr`).

use crate::dns::{DnsError, Lookups};
use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    pin::Pin,
};

/// `SenderIdStatus` (the names are what `X-MS-Exchange-Organization-SenderIdResult` carries).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pass,
    Neutral,
    SoftFail,
    Fail,
    None,
    TempError,
    PermError,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Pass => "Pass",
            Status::Neutral => "Neutral",
            Status::SoftFail => "SoftFail",
            Status::Fail => "Fail",
            Status::None => "None",
            Status::TempError => "TempError",
            Status::PermError => "PermError",
        }
    }
}

/// `SenderIdFailReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailReason {
    NotPermitted,
    MalformedDomain,
    DomainDoesNotExist,
}

impl FailReason {
    /// The words of the 550 5.7.1 answer.
    pub fn text(self) -> &'static str {
        match self {
            FailReason::NotPermitted => "Not Permitted",
            FailReason::MalformedDomain => "Malformed Domain",
            FailReason::DomainDoesNotExist => "Domain Does Not Exist",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SenderIdResult {
    pub status: Status,
    pub fail_reason: Option<FailReason>,
    pub explanation: Option<String>,
}

impl SenderIdResult {
    fn of(status: Status) -> Self {
        Self { status, fail_reason: None, explanation: None }
    }
    fn fail(reason: FailReason) -> Self {
        Self { status: Status::Fail, fail_reason: Some(reason), explanation: None }
    }
}

/// Everything a check needs about the message.
pub struct Request<'a> {
    pub dns: &'a Lookups,
    pub ip: IpAddr,
    /// The purported responsible address (`local@domain`).
    pub pra: &'a str,
    pub helo: &'a str,
    /// This server's name (`%{r}`).
    pub receiver: &'a str,
    /// Evaluate `exp=` (done only when failures are rejected, as `SpoofedDomainAction = Reject`).
    pub explain: bool,
    pub now: i64,
}

const MAX_DNS_TERMS: usize = 10;
const MAX_VALIDATIONS: usize = 10;
const MAX_PTR_NAMES: usize = 10;
const MAX_MX_HOSTS: usize = 10;

struct Run<'a> {
    req: &'a Request<'a>,
    validations: usize,
    /// The client address as IPv4 when it is an IPv4-mapped IPv6 address.
    ip: IpAddr,
}

type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// `SenderIdValidator.BeginCheckHost`: the verdict of the PRA's domain for the client address.
pub async fn check_host(req: &Request<'_>) -> SenderIdResult {
    let Some((_, domain)) = req.pra.rsplit_once('@').filter(|(l, d)| !l.is_empty() && valid_name(d)) else {
        return SenderIdResult::fail(FailReason::MalformedDomain);
    };
    let mut run = Run { req, validations: 0, ip: req.ip.to_canonical() };
    run.check_domain(domain.to_owned(), req.explain).await
}

fn valid_name(d: &str) -> bool {
    let d = d.trim_end_matches('.');
    !d.is_empty() && d.len() <= 253 && d.split('.').all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_graphic() && b != b'/' && b != b'%'))
}

/// `SelectSpfRecordForPRA`: the record to use, the text after the version; `Err(())` for several records.
fn select_record(txts: &[String]) -> Result<Option<String>, ()> {
    let (mut text, mut pra_seen, mut too_many) = (None::<String>, false, false);
    for t in txts {
        let t = t.to_ascii_lowercase();
        let t = t.trim_start();
        if !pra_seen && t.starts_with("v=spf1") && (t.len() == 6 || t.as_bytes()[6] == b' ') {
            if text.is_some() {
                too_many = true;
            }
            text = Some(t.to_owned());
        }
        // "spf2.0/pra,mfrom ..." records are for PRA checks and win over "v=spf1".
        if let Some(rest) = t.strip_prefix("spf2.") {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 0 && rest[digits..].starts_with('/') {
                let scopes = rest[digits + 1..].split(' ').next().unwrap_or("");
                if scopes.split(',').any(|s| s == "pra") {
                    if !pra_seen {
                        too_many = false;
                        pra_seen = true;
                    } else if text.is_some() {
                        return Err(());
                    }
                    text = Some(t.to_owned());
                }
            }
        }
    }
    if too_many {
        return Err(());
    }
    Ok(text.map(|t| t.find(' ').map_or(String::new(), |i| t[i..].to_owned())))
}

#[derive(Debug, Clone, PartialEq)]
enum Mech {
    All,
    Include(String),
    A(Option<String>, u8, u8),
    Mx(Option<String>, u8, u8),
    Ptr(Option<String>),
    Ip4(Ipv4Addr, u8),
    Ip6(Ipv6Addr, u8),
    Exists(String),
}

struct Directive {
    status: Status,
    mech: Mech,
}

struct Record {
    directives: Vec<Directive>,
    redirect: Option<String>,
    exp: Option<String>,
}

fn cidr_part(s: &str) -> Option<&str> {
    s.find('/').map(|i| &s[i..])
}

fn parse_cidrs(s: &str) -> Option<(u8, u8)> {
    // "[/ip4-cidr][//ip6-cidr]"
    let (mut v4, mut v6) = (32u8, 128u8);
    let (a, b) = match s.find("//") {
        Some(i) => (&s[..i], Some(&s[i + 2..])),
        None => (s, None),
    };
    if let Some(a) = a.strip_prefix('/') {
        v4 = a.parse().ok().filter(|n| *n <= 32)?;
    } else if !a.is_empty() {
        return None;
    }
    if let Some(b) = b {
        v6 = b.parse().ok().filter(|n| *n <= 128)?;
    }
    Some((v4, v6))
}

/// `SpfParser.ParseSpfRecord`; `None` is a syntax error or an unknown mechanism (PermError).
fn parse_record(text: &str) -> Option<Record> {
    let mut rec = Record { directives: vec![], redirect: None, exp: None };
    let mut dns_terms = 0;
    for term in text.split_ascii_whitespace() {
        // Modifier: name=value (the name is a letter followed by letters, digits, "-", "_", ".").
        if let Some((name, value)) = term.split_once('=') {
            let ok_name = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
            if ok_name {
                match name {
                    "redirect" => {
                        if rec.redirect.is_some() || value.is_empty() {
                            return None;
                        }
                        dns_terms += 1;
                        rec.redirect = Some(value.to_owned());
                    }
                    "exp" => {
                        if rec.exp.is_some() || value.is_empty() {
                            return None;
                        }
                        rec.exp = Some(value.to_owned());
                    }
                    _ => {} // unknown modifiers are ignored
                }
                continue;
            }
        }
        let (status, body) = match term.as_bytes()[0] {
            b'+' => (Status::Pass, &term[1..]),
            b'-' => (Status::Fail, &term[1..]),
            b'~' => (Status::SoftFail, &term[1..]),
            b'?' => (Status::Neutral, &term[1..]),
            _ => (Status::Pass, term),
        };
        let (name, arg) = match body.find([':', '/']) {
            Some(i) if body.as_bytes()[i] == b':' => (&body[..i], Some(&body[i + 1..])),
            Some(i) => (&body[..i], None),
            None => (body, None),
        };
        let name = name.to_ascii_lowercase();
        let mech = match name.as_str() {
            "all" if body.eq_ignore_ascii_case("all") => Mech::All,
            "include" => Mech::Include(arg.filter(|a| !a.is_empty())?.to_owned()),
            "a" | "mx" => {
                let (domain, cidr) = match arg {
                    Some(a) => (Some(a.split('/').next().unwrap_or("")).filter(|d| !d.is_empty()).map(str::to_owned), cidr_part(a)),
                    None => (None, cidr_part(body)),
                };
                let (v4, v6) = cidr.map_or(Some((32, 128)), parse_cidrs)?;
                if name == "a" { Mech::A(domain, v4, v6) } else { Mech::Mx(domain, v4, v6) }
            }
            "ptr" => Mech::Ptr(arg.filter(|a| !a.is_empty()).map(str::to_owned)),
            "ip4" => {
                let a = arg?;
                let (addr, len) = a.split_once('/').map_or((a, 32), |(x, l)| (x, l.parse().unwrap_or(255)));
                if len > 32 {
                    return None;
                }
                Mech::Ip4(addr.parse().ok()?, len)
            }
            "ip6" => {
                let a = arg?;
                // The address itself contains ':' so `arg` was split at the first one.
                let (addr, len) = a.split_once('/').map_or((a, 128), |(x, l)| (x, l.parse().unwrap_or(255)));
                if len > 128 {
                    return None;
                }
                Mech::Ip6(addr.parse().ok()?, len)
            }
            "exists" => Mech::Exists(arg.filter(|a| !a.is_empty())?.to_owned()),
            _ => return None,
        };
        if matches!(mech, Mech::Include(_) | Mech::A(..) | Mech::Mx(..) | Mech::Ptr(_) | Mech::Exists(_)) {
            dns_terms += 1;
        }
        rec.directives.push(Directive { status, mech });
    }
    (dns_terms <= MAX_DNS_TERMS).then_some(rec)
}

fn net_contains(net: IpAddr, len: u8, ip: IpAddr) -> bool {
    match (net, ip) {
        (IpAddr::V4(n), IpAddr::V4(i)) => len == 0 || (u32::from(n) >> (32 - len as u32)) == (u32::from(i) >> (32 - len as u32)),
        (IpAddr::V6(n), IpAddr::V6(i)) => len == 0 || (u128::from(n) >> (128 - len as u32)) == (u128::from(i) >> (128 - len as u32)),
        _ => false,
    }
}

enum Matched {
    Yes,
    No,
    Temp,
    Perm,
}

impl Run<'_> {
    fn check_domain(&mut self, domain: String, explain: bool) -> Boxed<'_, SenderIdResult> {
        Box::pin(async move {
            self.validations += 1;
            if self.validations > MAX_VALIDATIONS || !valid_name(&domain) {
                return SenderIdResult::of(Status::PermError);
            }
            let txts = match self.req.dns.txt(&domain).await {
                Ok(t) => t,
                Err(DnsError::NxDomain) => return SenderIdResult::fail(FailReason::DomainDoesNotExist),
                Err(DnsError::Temp) => return SenderIdResult::of(Status::TempError),
            };
            let text = match select_record(&txts) {
                Ok(Some(t)) => t,
                Ok(None) => return SenderIdResult::of(Status::None),
                Err(()) => return SenderIdResult::of(Status::PermError),
            };
            let Some(rec) = parse_record(&text) else { return SenderIdResult::of(Status::PermError) };
            for d in &rec.directives {
                match self.matches(&d.mech, &domain).await {
                    Matched::Yes => {
                        let mut r = SenderIdResult::of(d.status);
                        if d.status == Status::Fail {
                            r.fail_reason = Some(FailReason::NotPermitted);
                            if explain {
                                r.explanation = self.explanation(&rec, &domain).await;
                            }
                        }
                        return r;
                    }
                    Matched::No => {}
                    Matched::Temp => return SenderIdResult::of(Status::TempError),
                    Matched::Perm => return SenderIdResult::of(Status::PermError),
                }
            }
            // The redirect modifier applies only when no "all" mechanism is present.
            if let (Some(target), false) = (&rec.redirect, rec.directives.iter().any(|d| d.mech == Mech::All)) {
                let Some(t) = self.expand(target, &domain, false).await else { return SenderIdResult::of(Status::PermError) };
                return self.check_domain(t, explain).await;
            }
            SenderIdResult::of(Status::Neutral)
        })
    }

    /// `ExpSpfModifier`: the domain's explanation string, `None` when there is none or it is unusable.
    async fn explanation(&mut self, rec: &Record, domain: &str) -> Option<String> {
        let name = self.expand(rec.exp.as_ref()?, domain, false).await?;
        let txts = self.req.dns.txt(&name).await.ok()?;
        let [one] = txts.as_slice() else { return None };
        let e = self.expand(one, domain, true).await?;
        (e.is_ascii() && !e.is_empty()).then_some(e)
    }

    fn mech_domain(&self, arg: &Option<String>, current: &str) -> Option<String> {
        arg.clone().or_else(|| Some(current.to_owned()))
    }

    async fn matches(&mut self, mech: &Mech, current: &str) -> Matched {
        let ip = self.ip;
        match mech {
            Mech::All => Matched::Yes,
            Mech::Ip4(net, len) => if net_contains(IpAddr::V4(*net), *len, ip) { Matched::Yes } else { Matched::No },
            Mech::Ip6(net, len) => if net_contains(IpAddr::V6(*net), *len, ip) { Matched::Yes } else { Matched::No },
            Mech::Include(spec) => {
                let Some(d) = self.expand(spec, current, false).await else { return Matched::Perm };
                match self.check_domain(d, false).await.status {
                    Status::Pass => Matched::Yes,
                    Status::Neutral | Status::SoftFail | Status::Fail => Matched::No,
                    Status::TempError => Matched::Temp,
                    Status::None | Status::PermError => Matched::Perm,
                }
            }
            Mech::A(arg, v4, v6) => {
                let spec = self.mech_domain(arg, current).unwrap_or_default();
                let Some(d) = self.expand(&spec, current, false).await else { return Matched::Perm };
                self.host_has_ip(&d, if ip.is_ipv4() { *v4 } else { *v6 }).await
            }
            Mech::Mx(arg, v4, v6) => {
                let spec = self.mech_domain(arg, current).unwrap_or_default();
                let Some(d) = self.expand(&spec, current, false).await else { return Matched::Perm };
                let hosts = match self.req.dns.mx(&d).await {
                    Ok(h) => h,
                    Err(DnsError::NxDomain) => return Matched::No,
                    Err(DnsError::Temp) => return Matched::Temp,
                };
                for h in hosts.iter().take(MAX_MX_HOSTS) {
                    match self.host_has_ip(h, if ip.is_ipv4() { *v4 } else { *v6 }).await {
                        Matched::No => {}
                        other => return other,
                    }
                }
                Matched::No
            }
            Mech::Ptr(arg) => {
                let spec = self.mech_domain(arg, current).unwrap_or_default();
                let Some(d) = self.expand(&spec, current, false).await else { return Matched::Perm };
                if self.validated_name(&d).await.is_some() { Matched::Yes } else { Matched::No }
            }
            Mech::Exists(spec) => {
                let Some(d) = self.expand(spec, current, false).await else { return Matched::Perm };
                if !valid_name(&d) {
                    return Matched::Perm;
                }
                match self.req.dns.a(&d).await {
                    Ok(v) if !v.is_empty() => Matched::Yes,
                    Ok(_) | Err(DnsError::NxDomain) => Matched::No,
                    Err(DnsError::Temp) => Matched::Temp,
                }
            }
        }
    }

    /// Whether one of the addresses of `host` is the client's, within `len` bits.
    async fn host_has_ip(&self, host: &str, len: u8) -> Matched {
        if !valid_name(host) {
            return Matched::No;
        }
        let addrs: Result<Vec<IpAddr>, DnsError> = match self.ip {
            IpAddr::V4(_) => self.req.dns.a(host).await.map(|v| v.into_iter().map(IpAddr::V4).collect()),
            IpAddr::V6(_) => self.req.dns.aaaa(host).await.map(|v| v.into_iter().map(IpAddr::V6).collect()),
        };
        match addrs {
            Ok(a) => if a.iter().any(|n| net_contains(*n, len, self.ip)) { Matched::Yes } else { Matched::No },
            Err(DnsError::NxDomain) => Matched::No,
            Err(DnsError::Temp) => Matched::Temp,
        }
    }

    /// `PtrSpfMechanism`: a host name of the client that resolves back to it and lies within `domain`.
    async fn validated_name(&self, domain: &str) -> Option<String> {
        let names = self.req.dns.ptr(self.ip).await.ok()?;
        let domain = domain.to_ascii_lowercase();
        for n in names.into_iter().take(MAX_PTR_NAMES) {
            let l = n.to_ascii_lowercase();
            if !(l == domain || l.ends_with(&format!(".{domain}"))) {
                continue;
            }
            if let Matched::Yes = self.host_has_ip(&n, if self.ip.is_ipv4() { 32 } else { 128 }).await {
                return Some(n);
            }
        }
        None
    }

    /// `SpfMacro`: expands `%{s}`, `%{l}`, `%{o}`, `%{d}`, `%{i}`, `%{p}`, `%{v}`, `%{h}` (and `%{c}`, `%{r}`,
    /// `%{t}` when `explanation`), the transformers and `%%`, `%_`, `%-`. `None` for a malformed macro.
    async fn expand(&self, spec: &str, current: &str, explanation: bool) -> Option<String> {
        let mut out = String::new();
        let mut chars = spec.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '%' {
                out.push(c);
                continue;
            }
            match chars.next()? {
                '%' => out.push('%'),
                '_' => out.push(' '),
                '-' => out.push_str("%20"),
                '{' => {
                    let mut inner = String::new();
                    loop {
                        match chars.next()? {
                            '}' => break,
                            ch => inner.push(ch),
                        }
                    }
                    let letter = inner.chars().next()?.to_ascii_lowercase();
                    let upper = inner.chars().next()?.is_ascii_uppercase();
                    let (local, domain) = self.req.pra.rsplit_once('@').unwrap_or(("postmaster", self.req.pra));
                    let value = match letter {
                        's' => self.req.pra.to_owned(),
                        'l' => local.to_owned(),
                        'o' => domain.to_owned(),
                        'd' => current.to_owned(),
                        'i' => match self.ip {
                            IpAddr::V4(a) => a.to_string(),
                            IpAddr::V6(a) => a.octets().iter().flat_map(|b| [b >> 4, b & 15]).map(|n| format!("{n:x}")).collect::<Vec<_>>().join("."),
                        },
                        'p' => self.validated_name(current).await.unwrap_or_else(|| "unknown".into()),
                        'v' => if self.ip.is_ipv4() { "in-addr".into() } else { "ip6".into() },
                        'h' => if self.req.helo.is_empty() { "unknown".into() } else { self.req.helo.to_owned() },
                        'c' if explanation => self.req.ip.to_string(),
                        'r' if explanation => self.req.receiver.to_owned(),
                        't' if explanation => self.req.now.to_string(),
                        _ => return None,
                    };
                    let rest = &inner[1..];
                    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                    let rest = &rest[digits.len()..];
                    let (reverse, delims) = match rest.strip_prefix(['r', 'R']) {
                        Some(d) => (true, d),
                        None => (false, rest),
                    };
                    if !delims.chars().all(|c| ".-+,/_=".contains(c)) {
                        return None;
                    }
                    let delims = if delims.is_empty() { "." } else { delims };
                    let mut parts: Vec<&str> = value.split(|c| delims.contains(c)).collect();
                    if reverse {
                        parts.reverse();
                    }
                    if !digits.is_empty() {
                        let n: usize = digits.parse().ok().filter(|n| *n > 0)?;
                        if parts.len() > n {
                            parts = parts[parts.len() - n..].to_vec();
                        }
                    }
                    let joined = parts.join(".");
                    out.push_str(&if upper { url_escape(&joined) } else { joined });
                }
                _ => return None,
            }
        }
        // A domain-spec that came out longer than a name keeps its right-most labels.
        if !explanation && out.len() > 253 {
            let labels: Vec<&str> = out.split('.').collect();
            let mut keep = vec![];
            let mut len = 0;
            for l in labels.iter().rev() {
                if len + l.len() + 1 > 253 {
                    break;
                }
                len += l.len() + 1;
                keep.push(*l);
            }
            keep.reverse();
            out = keep.join(".");
        }
        Some(out)
    }
}

fn url_escape(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mockdns::MockDns;
    use ex_core::config::{Dns, DnsServer};

    async fn lookups(dns: &MockDns) -> Lookups {
        let d = Dns { external_dns_adapter_enabled: false, external_dns_servers: vec![DnsServer(dns.addr)], ..Dns::default() };
        // A resolver per mock server: the process-wide cache is keyed by the server address.
        Lookups::for_config(&d).unwrap()
    }

    async fn check(dns: &MockDns, ip: &str, pra: &str, explain: bool) -> SenderIdResult {
        let l = lookups(dns).await;
        check_host(&Request { dns: &l, ip: ip.parse().unwrap(), pra, helo: "mail.test", receiver: "mx.local", explain, now: 0 }).await
    }

    async fn status(dns: &MockDns, ip: &str, pra: &str) -> Status {
        check(dns, ip, pra, false).await.status
    }

    #[test]
    fn record_selection() {
        let s = |v: &[&str]| select_record(&v.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert_eq!(s(&["v=spf1 -all"]), Ok(Some(" -all".into())));
        assert_eq!(s(&["V=SPF1 +A"]), Ok(Some(" +a".into())));
        assert_eq!(s(&["v=spf1"]), Ok(Some("".into())));
        assert_eq!(s(&["other", "v=spf10 -all"]), Ok(None));
        assert_eq!(s(&["v=spf1 -all", "v=spf1 +all"]), Err(()));
        assert_eq!(s(&["v=spf1 -all", "spf2.0/pra ~all"]), Ok(Some(" ~all".into())), "the PRA record wins");
        assert_eq!(s(&["spf2.0/mfrom ~all"]), Ok(None));
    }

    #[test]
    fn parsing() {
        assert!(parse_record(" ip4:192.0.2.0/24 a mx:mail.example/30//96 -all").is_some());
        assert!(parse_record(" ptr:example.com exists:%{i}.bl.example include:x.example redirect=y.example exp=e.example foo=bar").is_some());
        assert!(parse_record(" frobnicate").is_none(), "unknown mechanism");
        assert!(parse_record(" ip4:192.0.2.0/33").is_none());
        assert!(parse_record(" ip4:not-an-ip").is_none());
        assert!(parse_record(" include").is_none());
        assert!(parse_record(" redirect=a redirect=b").is_none());
        let eleven = " a".repeat(11);
        assert!(parse_record(&eleven).is_none(), "more than 10 DNS-based terms");
        assert!(parse_record(&" a".repeat(10)).is_some());
        assert!(parse_record(" ip6:2001:db8::/32 -all").is_some());
    }

    #[tokio::test]
    async fn mechanisms_and_qualifiers() {
        let dns = MockDns::start().await;
        dns.txt("pass.test", "v=spf1 ip4:192.0.2.0/24 -all");
        dns.txt("soft.test", "v=spf1 ~all");
        dns.txt("neutral.test", "v=spf1 ?all");
        dns.txt("empty.test", "v=spf1");
        dns.txt("nospf.test", "hello world");
        dns.txt("a.test", "v=spf1 a -all");
        dns.a("a.test", "198.51.100.7");
        dns.txt("mx.test", "v=spf1 mx:mail.mx.test/24 -all");
        dns.mx("mail.mx.test", 10, "h1.mx.test");
        dns.mx("mx.test", 10, "h1.mx.test");
        dns.a("h1.mx.test", "203.0.113.5");
        dns.a("mail.mx.test", "203.0.113.200");
        dns.txt("v6.test", "v=spf1 ip6:2001:db8::/32 -all");
        dns.txt("bad.test", "v=spf1 bogus -all");
        dns.txt("two.test", "v=spf1 -all");
        dns.txt("two.test", "v=spf1 +all");
        dns.txt("ex.test", "v=spf1 exists:%{ir}.bl.ex.test -all");
        dns.a("7.100.51.198.bl.ex.test", "127.0.0.2");
        dns.break_name("down.test");
        assert_eq!(status(&dns, "192.0.2.77", "u@pass.test").await, Status::Pass);
        let f = check(&dns, "198.51.100.1", "u@pass.test", false).await;
        assert_eq!((f.status, f.fail_reason), (Status::Fail, Some(FailReason::NotPermitted)));
        assert_eq!(status(&dns, "1.2.3.4", "u@soft.test").await, Status::SoftFail);
        assert_eq!(status(&dns, "1.2.3.4", "u@neutral.test").await, Status::Neutral);
        assert_eq!(status(&dns, "1.2.3.4", "u@empty.test").await, Status::Neutral, "no mechanism matches");
        assert_eq!(status(&dns, "1.2.3.4", "u@nospf.test").await, Status::None);
        assert_eq!(status(&dns, "198.51.100.7", "u@a.test").await, Status::Pass);
        assert_eq!(status(&dns, "198.51.100.8", "u@a.test").await, Status::Fail);
        assert_eq!(status(&dns, "203.0.113.99", "u@mx.test").await, Status::Pass, "/24 around mail.mx.test");
        assert_eq!(status(&dns, "203.0.114.99", "u@mx.test").await, Status::Fail);
        assert_eq!(status(&dns, "2001:db8:1::1", "u@v6.test").await, Status::Pass);
        assert_eq!(status(&dns, "2001:db9::1", "u@v6.test").await, Status::Fail);
        assert_eq!(status(&dns, "::ffff:192.0.2.5", "u@pass.test").await, Status::Pass, "IPv4-mapped client");
        assert_eq!(status(&dns, "1.2.3.4", "u@bad.test").await, Status::PermError);
        assert_eq!(status(&dns, "1.2.3.4", "u@two.test").await, Status::PermError, "two SPF records");
        assert_eq!(status(&dns, "198.51.100.7", "u@ex.test").await, Status::Pass, "macro in exists");
        assert_eq!(status(&dns, "1.2.3.4", "u@down.test").await, Status::TempError);
        let nx = check(&dns, "1.2.3.4", "u@nonexistent.test", false).await;
        assert_eq!((nx.status, nx.fail_reason), (Status::Fail, Some(FailReason::DomainDoesNotExist)));
        let mal = check(&dns, "1.2.3.4", "not-an-address", false).await;
        assert_eq!((mal.status, mal.fail_reason), (Status::Fail, Some(FailReason::MalformedDomain)));
    }

    #[tokio::test]
    async fn include_redirect_and_limits() {
        let dns = MockDns::start().await;
        dns.txt("inc.test", "v=spf1 include:ok.test include:no.test -all");
        dns.txt("ok.test", "v=spf1 ip4:192.0.2.1 -all");
        dns.txt("no.test", "v=spf1 ip4:192.0.2.2 -all");
        dns.txt("incnone.test", "v=spf1 include:missing-record.test -all");
        dns.txt("missing-record.test", "just text");
        dns.txt("red.test", "v=spf1 redirect=ok.test");
        dns.txt("redall.test", "v=spf1 -all redirect=ok.test");
        dns.txt("loop.test", "v=spf1 include:loop.test -all");
        dns.txt("incfail.test", "v=spf1 include:no.test ~all");
        assert_eq!(status(&dns, "192.0.2.1", "u@inc.test").await, Status::Pass);
        assert_eq!(status(&dns, "192.0.2.2", "u@inc.test").await, Status::Pass);
        assert_eq!(status(&dns, "192.0.2.3", "u@inc.test").await, Status::Fail);
        assert_eq!(status(&dns, "192.0.2.3", "u@incfail.test").await, Status::SoftFail, "a failing include is just no match");
        assert_eq!(status(&dns, "192.0.2.1", "u@incnone.test").await, Status::PermError, "include of a domain without a record");
        assert_eq!(status(&dns, "192.0.2.1", "u@red.test").await, Status::Pass);
        assert_eq!(status(&dns, "192.0.2.9", "u@red.test").await, Status::Fail);
        assert_eq!(status(&dns, "192.0.2.1", "u@redall.test").await, Status::Fail, "redirect is ignored next to all");
        assert_eq!(status(&dns, "192.0.2.1", "u@loop.test").await, Status::PermError, "more than 10 nested validations");
    }

    #[tokio::test]
    async fn explanation_only_when_asked() {
        let dns = MockDns::start().await;
        dns.txt("e.test", "v=spf1 -all exp=why.e.test");
        dns.txt("why.e.test", "%{i} may not send as %{s}; see %{d}");
        let r = check(&dns, "192.0.2.9", "u@e.test", true).await;
        assert_eq!(r.explanation.as_deref(), Some("192.0.2.9 may not send as u@e.test; see e.test"));
        assert_eq!(check(&dns, "192.0.2.9", "u@e.test", false).await.explanation, None);
    }

    #[tokio::test]
    async fn ptr_mechanism() {
        let dns = MockDns::start().await;
        dns.txt("p.test", "v=spf1 ptr:p.test -all");
        dns.txt("pn.test", "v=spf1 ptr:other.test -all");
        // The mock answers PTR from its table: 9.2.0.192.in-addr.arpa -> host.p.test, which resolves back.
        dns.ptr("9.2.0.192.in-addr.arpa", "host.p.test");
        dns.a("host.p.test", "192.0.2.9");
        assert_eq!(status(&dns, "192.0.2.9", "u@p.test").await, Status::Pass);
        assert_eq!(status(&dns, "192.0.2.9", "u@pn.test").await, Status::Fail);
        assert_eq!(status(&dns, "192.0.2.10", "u@p.test").await, Status::Fail);
    }

    #[test]
    fn macros_expand() {
        // Pure macro logic needs no DNS: build a request over an unused resolver.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let dns = Dns::default();
            let l = Lookups::for_config(&Dns { external_dns_servers: vec![ex_core::config::DnsServer("127.0.0.1:9".parse().unwrap())], ..dns }).unwrap();
            let req = Request { dns: &l, ip: "192.0.2.3".parse().unwrap(), pra: "strong-bad@email.example.com", helo: "mx.example.org", receiver: "r.test", explain: false, now: 5 };
            let run = Run { req: &req, validations: 0, ip: req.ip };
            let x = |s: &'static str| run.expand(s, "email.example.com", false);
            assert_eq!(x("%{s}").await.unwrap(), "strong-bad@email.example.com");
            assert_eq!(x("%{o}").await.unwrap(), "email.example.com");
            assert_eq!(x("%{l}").await.unwrap(), "strong-bad");
            assert_eq!(x("%{d4}").await.unwrap(), "email.example.com");
            assert_eq!(x("%{d2}").await.unwrap(), "example.com");
            assert_eq!(x("%{d1}").await.unwrap(), "com");
            assert_eq!(x("%{dr}").await.unwrap(), "com.example.email");
            assert_eq!(x("%{d2r}").await.unwrap(), "example.email");
            assert_eq!(x("%{l-}").await.unwrap(), "strong.bad");
            assert_eq!(x("%{lr-}").await.unwrap(), "bad.strong");
            assert_eq!(x("%{ir}.%{v}._spf.%{d2}").await.unwrap(), "3.2.0.192.in-addr._spf.example.com");
            assert_eq!(x("%{h}").await.unwrap(), "mx.example.org");
            assert_eq!(x("a%%b%_c%-d").await.unwrap(), "a%b c%20d");
            assert!(x("%{z}").await.is_none());
            assert!(x("%{c}").await.is_none(), "c, r and t only in explanations");
            assert!(x("%x").await.is_none());
        });
    }
}
