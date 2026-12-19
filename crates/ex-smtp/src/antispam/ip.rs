//! Connection Filtering: the IP Allow List, the IP Block List and the block list providers
//! (`Microsoft.Exchange.Transport.Agent.ConnectionFiltering.ConnectionFilteringAgent`, `IPPermission`).

use crate::dns::Lookups;
use ex_core::config::{BlockListProvider, IpEntry};
use std::net::{IpAddr, Ipv4Addr};

/// Whether `ip` lies in an entry of the list that has not expired at `now` (Unix seconds).
pub fn listed(entries: &[IpEntry], ip: IpAddr, now: i64) -> bool {
    let ip = ip.to_canonical();
    entries.iter().any(|e| {
        let Ok((lo, hi)) = e.range() else { return false };
        if e.expires_at().ok().flatten().is_some_and(|t| t <= now) {
            return false;
        }
        let (lo, hi) = (lo.to_canonical(), hi.to_canonical());
        lo.is_ipv4() == ip.is_ipv4() && lo <= ip && ip <= hi
    })
}

/// `string.Format(template, args)` with `{0}`, `{1}`, ... and `{{`, `}}`; `None` for a malformed template.
pub fn format_template(template: &str, args: &[&str]) -> Option<String> {
    let mut out = String::new();
    let mut it = template.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '{' if it.peek() == Some(&'{') => {
                it.next();
                out.push('{');
            }
            '}' if it.peek() == Some(&'}') => {
                it.next();
                out.push('}');
            }
            '{' => {
                let mut n = String::new();
                loop {
                    match it.next()? {
                        '}' => break,
                        d if d.is_ascii_digit() => n.push(d),
                        _ => return None,
                    }
                }
                out.push_str(args.get(n.parse::<usize>().ok()?)?);
            }
            '}' => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// `MatchResult`: whether the A records a provider answered match its criteria.
pub fn provider_matches(p: &BlockListProvider, answers: &[Ipv4Addr]) -> bool {
    answers.iter().any(|a| {
        p.any_match
            || p.bitmask_match.is_some_and(|m| match m {
                IpAddr::V4(m) => m.octets().iter().zip(a.octets()).any(|(x, y)| x & y != 0),
                IpAddr::V6(_) => false,
            })
            || p.ip_addresses_match.contains(&IpAddr::V4(*a))
    })
}

/// `<reversed address>.<lookup domain>` as the agent queries it.
pub fn query_name(ip: Ipv4Addr, lookup_domain: &str) -> String {
    let o = ip.octets();
    format!("{}.{}.{}.{}.{}", o[3], o[2], o[1], o[0], lookup_domain.trim_end_matches('.'))
}

/// Queries the enabled providers by priority (at most 25) for an IPv4 address; the first that matches wins.
/// IPv6 addresses are not checked (as in the original). Failed lookups count as "not listed".
/// Returns the provider and the rejection text.
pub async fn query_providers<'a>(dns: &Lookups, providers: &'a [BlockListProvider], ip: IpAddr) -> Option<(&'a BlockListProvider, String)> {
    let IpAddr::V4(v4) = ip.to_canonical() else { return None };
    let mut sorted: Vec<&BlockListProvider> = providers.iter().filter(|p| p.enabled).collect();
    sorted.sort_by_key(|p| p.priority);
    for p in sorted.into_iter().take(25) {
        let Ok(answers) = dns.a(&query_name(v4, &p.lookup_domain)).await else { continue };
        if answers.is_empty() || !provider_matches(p, &answers) {
            continue;
        }
        let text = if p.rejection_response.is_empty() {
            DEFAULT_PROVIDER_REJECTION.to_owned()
        } else {
            format_template(&p.rejection_response, &[&v4.to_string(), &p.name, &p.lookup_domain]).unwrap_or_else(|| DEFAULT_PROVIDER_REJECTION.to_owned())
        };
        return Some((p, text));
    }
    None
}

pub const DEFAULT_PROVIDER_REJECTION: &str = "Recipient not on bypass list, your IP has been found on a block list";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mockdns::MockDns;
    use ex_core::config::{Dns, DnsServer};

    fn entry(ip: Option<&str>, range: Option<&str>, exp: Option<&str>) -> IpEntry {
        IpEntry { ip_address: ip.map(|i| i.parse().unwrap()), ip_range: range.map(Into::into), expiration_time: exp.map(Into::into), comment: String::new() }
    }

    fn provider(name: &str, domain: &str) -> BlockListProvider {
        BlockListProvider {
            name: name.into(),
            lookup_domain: domain.into(),
            enabled: true,
            any_match: false,
            bitmask_match: None,
            ip_addresses_match: vec![],
            priority: i32::MAX,
            rejection_response: String::new(),
        }
    }

    #[test]
    fn lists_ranges_and_expiry() {
        let now = 1_800_000_000;
        let l = [entry(Some("192.0.2.1"), None, None), entry(None, Some("10.0.0.5-10.0.0.9"), None), entry(None, Some("172.16.0.0/12"), Some("2030-01-01T00:00:00Z")), entry(None, Some("fd00::/8"), None)];
        for (ip, want) in [("192.0.2.1", true), ("192.0.2.2", false), ("10.0.0.4", false), ("10.0.0.5", true), ("10.0.0.9", true), ("10.0.0.10", false), ("172.31.255.255", true), ("172.32.0.0", false), ("fd12::1", true), ("::ffff:192.0.2.1", true)] {
            assert_eq!(listed(&l, ip.parse().unwrap(), now), want, "{ip}");
        }
        // An entry stops counting once its ExpirationTime has passed.
        let expired = [entry(Some("192.0.2.1"), None, Some("2026-01-01T00:00:00Z"))];
        assert!(!listed(&expired, "192.0.2.1".parse().unwrap(), now));
        assert!(listed(&expired, "192.0.2.1".parse().unwrap(), ex_core::config::parse_rfc3339("2025-12-31T23:59:59Z").unwrap()));
    }

    #[test]
    fn templates() {
        assert_eq!(format_template("External client with IP address {0} is out", &["1.2.3.4"]).unwrap(), "External client with IP address 1.2.3.4 is out");
        assert_eq!(format_template("{1} says {0} {{x}}", &["a", "b"]).unwrap(), "b says a {x}");
        assert!(format_template("{2}", &["a"]).is_none());
        assert!(format_template("{x}", &["a"]).is_none());
        assert!(format_template("oops }", &[]).is_none());
    }

    #[test]
    fn match_criteria() {
        let a = |s: &str| s.parse::<Ipv4Addr>().unwrap();
        let mut p = provider("p", "bl.test");
        assert!(!provider_matches(&p, &[a("127.0.0.2")]), "no criteria, no match");
        p.any_match = true;
        assert!(provider_matches(&p, &[a("127.9.9.9")]));
        assert!(!provider_matches(&p, &[]));
        p.any_match = false;
        p.bitmask_match = Some("0.0.0.2".parse().unwrap());
        assert!(provider_matches(&p, &[a("127.0.0.2")]));
        assert!(provider_matches(&p, &[a("127.0.0.3")]), "bit 2 is set in 3");
        assert!(provider_matches(&p, &[a("127.0.0.6")]));
        assert!(!provider_matches(&p, &[a("127.0.0.5")]), "bit 2 is clear in 5");
        assert!(!provider_matches(&p, &[a("127.0.0.1")]));
        // The comparison is byte by byte, as the original does it: a mask byte 127 matches any answer byte with a
        // common bit, so "127.0.0.2" matches every 127.x.y.z answer.
        p.bitmask_match = Some("127.0.0.2".parse().unwrap());
        assert!(provider_matches(&p, &[a("127.0.0.1")]));
        p.bitmask_match = None;
        p.ip_addresses_match = vec!["127.0.0.4".parse().unwrap(), "127.0.0.8".parse().unwrap()];
        assert!(provider_matches(&p, &[a("127.0.0.1"), a("127.0.0.8")]));
        assert!(!provider_matches(&p, &[a("127.0.0.2")]));
    }

    #[tokio::test]
    async fn providers_are_queried_by_priority_with_return_codes() {
        let dns = MockDns::start().await;
        let l = Lookups::for_config(&Dns { external_dns_adapter_enabled: false, external_dns_servers: vec![DnsServer(dns.addr)], ..Dns::default() }).unwrap();
        assert_eq!(query_name("192.0.2.99".parse().unwrap(), "bl.test."), "99.2.0.192.bl.test");
        dns.a("99.2.0.192.first.test", "127.0.0.5");
        dns.a("99.2.0.192.second.test", "127.0.0.2");
        dns.a("99.2.0.192.off.test", "127.0.0.2");
        dns.break_name("99.2.0.192.broken.test");
        let mut first = provider("first", "first.test");
        first.bitmask_match = Some("0.0.0.2".parse().unwrap()); // 127.0.0.5 has no bit 2: no match
        first.priority = 1;
        let mut second = provider("second", "second.test");
        second.ip_addresses_match = vec!["127.0.0.2".parse().unwrap()];
        second.priority = 2;
        second.rejection_response = "{0} is listed by {1} ({2})".into();
        let mut off = provider("off", "off.test");
        off.any_match = true;
        off.enabled = false;
        off.priority = 0;
        let mut broken = provider("broken", "broken.test");
        broken.any_match = true;
        broken.priority = 0;
        let ps = vec![second.clone(), first.clone(), off, broken];
        let ip: IpAddr = "192.0.2.99".parse().unwrap();
        let (p, text) = query_providers(&l, &ps, ip).await.expect("listed by second");
        assert_eq!((p.name.as_str(), text.as_str()), ("second", "192.0.2.99 is listed by second (second.test)"));
        assert_eq!(dns.query_count("99.2.0.192.off.test"), 0, "disabled providers are not queried");
        assert!(query_providers(&l, &[first.clone()], ip).await.is_none(), "return code does not match the bitmask");
        let mut bad_fmt = second.clone();
        bad_fmt.rejection_response = "{9}".into();
        assert_eq!(query_providers(&l, &[bad_fmt], ip).await.unwrap().1, DEFAULT_PROVIDER_REJECTION);
        assert!(query_providers(&l, &ps, "192.0.2.100".parse().unwrap()).await.is_none(), "unlisted address");
        assert!(query_providers(&l, &ps, "2001:db8::1".parse().unwrap()).await.is_none(), "IPv6 is not checked");
        let none: Vec<BlockListProvider> = (0..30).map(|i| provider(&format!("p{i}"), &format!("p{i}.test"))).collect();
        let mut last = provider("last", "p29.test");
        last.any_match = true;
        dns.a("99.2.0.192.p29.test", "127.0.0.2");
        let mut many = none[..25].to_vec();
        many.push(last);
        assert!(query_providers(&l, &many, ip).await.is_none(), "only the first 25 providers are queried");
    }
}
