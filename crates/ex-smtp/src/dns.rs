//! The DNS resolver of the transport service (`Set-TransportService -ExternalDNSServers`), shared by the outbound
//! queue's MX lookups and the anti-spam agents (Sender ID, block list providers).
//!
//! One resolver per distinct `[dns]` section, kept for the life of the process: hickory caches answers by their
//! TTL (and negative answers by the SOA minimum), so repeated senders cost no queries.

use ex_core::config::{Dns, DnsProtocolOption};
use hickory_resolver::{
    TokioResolver,
    config::{ConnectionConfig, NameServerConfig, ResolverConfig, ResolverOpts},
    proto::rr::{RData, RecordType},
    system_conf::read_system_conf,
};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

/// Answers cached per resolver (entries, not bytes).
const CACHE_ENTRIES: u64 = 4096;
/// Seconds to wait for one answer from a server (per attempt).
const TIMEOUT: Duration = Duration::from_secs(2);

/// Resolver configuration from `[dns]`: the listed servers (UDP, then TCP for truncated answers, as
/// `ExternalDNSProtocolOption` says), or the system's.
pub fn resolver_parts(dns: &Dns) -> Result<(ResolverConfig, ResolverOpts), String> {
    let (config, mut opts) = if dns.servers().is_empty() {
        read_system_conf().map_err(|e| format!("reading the system resolver configuration: {e}"))?
    } else {
        let servers = dns
            .servers()
            .iter()
            .map(|s| {
                let mut conns = Vec::new();
                if dns.external_dns_protocol_option != DnsProtocolOption::UseTcpOnly {
                    let mut udp = ConnectionConfig::udp();
                    udp.port = s.0.port();
                    conns.push(udp);
                }
                if dns.external_dns_protocol_option != DnsProtocolOption::UseUdpOnly {
                    let mut tcp = ConnectionConfig::tcp();
                    tcp.port = s.0.port();
                    conns.push(tcp);
                }
                NameServerConfig::new(s.0.ip(), true, conns)
            })
            .collect();
        (ResolverConfig::from_parts(None, vec![], servers), ResolverOpts::default())
    };
    opts.timeout = TIMEOUT;
    opts.attempts = 2;
    opts.cache_size = CACHE_ENTRIES;
    Ok((config, opts))
}

/// What tells one `[dns]` section from another.
pub(crate) fn section_key(dns: &Dns) -> String {
    format!("{:?}/{:?}", dns.servers().iter().map(|s| s.0).collect::<Vec<_>>(), dns.external_dns_protocol_option)
}

/// A resolver for this `[dns]` section, shared process-wide.
pub fn resolver(dns: &Dns) -> Result<Arc<TokioResolver>, String> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<TokioResolver>>>> = OnceLock::new();
    let key = section_key(dns);
    let mut map = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = map.get(&key) {
        return Ok(r.clone());
    }
    let r = new_resolver(dns)?;
    map.insert(key, r.clone());
    Ok(r)
}

fn new_resolver(dns: &Dns) -> Result<Arc<TokioResolver>, String> {
    let (cfg, opts) = resolver_parts(dns)?;
    let r = hickory_resolver::Resolver::builder_with_config(cfg, hickory_resolver::net::runtime::TokioRuntimeProvider::default())
        .with_options(opts)
        .build()
        .map_err(|e| format!("building the DNS resolver: {e}"))?;
    Ok(Arc::new(r))
}

/// Why a lookup produced no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DnsError {
    /// The name does not exist (NXDOMAIN).
    NxDomain,
    /// Timeout, SERVFAIL or another failure that may pass.
    Temp,
}

/// Typed lookups for the anti-spam agents. `Ok(vec![])` means the name exists but has no such record.
#[derive(Clone)]
pub struct Lookups(pub Arc<TokioResolver>);

fn fqdn(name: &str) -> String {
    format!("{}.", name.trim_end_matches('.'))
}

impl Lookups {
    pub fn for_config(dns: &Dns) -> Result<Self, String> {
        resolver(dns).map(Self)
    }

    /// With nothing remembered: for an administrator who looks for a record he has just published, the "no such name" of a
    /// minute ago is the wrong answer.
    pub fn fresh(dns: &Dns) -> Result<Self, String> {
        new_resolver(dns).map(Self)
    }

    async fn answers(&self, name: &str, ty: RecordType) -> Result<Vec<RData>, DnsError> {
        match self.0.lookup(fqdn(name).as_str(), ty).await {
            Ok(l) => Ok(l.answers().iter().filter(|r| r.record_type() == ty).map(|r| r.data.clone()).collect()),
            Err(e) if e.is_nx_domain() => Err(DnsError::NxDomain),
            Err(e) if e.is_no_records_found() => Ok(vec![]),
            Err(_) => Err(DnsError::Temp),
        }
    }

    /// TXT records, each with its strings joined.
    pub async fn txt(&self, name: &str) -> Result<Vec<String>, DnsError> {
        Ok(self
            .answers(name, RecordType::TXT)
            .await?
            .into_iter()
            .filter_map(|d| match d {
                RData::TXT(t) => Some(t.txt_data.iter().map(|s| String::from_utf8_lossy(s)).collect::<String>()),
                _ => None,
            })
            .collect())
    }

    pub async fn a(&self, name: &str) -> Result<Vec<Ipv4Addr>, DnsError> {
        Ok(self.answers(name, RecordType::A).await?.into_iter().filter_map(|d| if let RData::A(a) = d { Some(a.0) } else { None }).collect())
    }

    pub async fn aaaa(&self, name: &str) -> Result<Vec<std::net::Ipv6Addr>, DnsError> {
        Ok(self.answers(name, RecordType::AAAA).await?.into_iter().filter_map(|d| if let RData::AAAA(a) = d { Some(a.0) } else { None }).collect())
    }

    /// MX exchange host names.
    pub async fn mx(&self, name: &str) -> Result<Vec<String>, DnsError> {
        Ok(self
            .answers(name, RecordType::MX)
            .await?
            .into_iter()
            .filter_map(|d| if let RData::MX(m) = d { Some(m.exchange.to_utf8().trim_end_matches('.').to_owned()) } else { None })
            .collect())
    }

    /// PTR host names of an address.
    pub async fn ptr(&self, ip: IpAddr) -> Result<Vec<String>, DnsError> {
        let name = hickory_resolver::proto::rr::Name::from(ip).to_utf8();
        Ok(self
            .answers(&name, RecordType::PTR)
            .await?
            .into_iter()
            .filter_map(|d| if let RData::PTR(p) = d { Some(p.0.to_utf8().trim_end_matches('.').to_owned()) } else { None })
            .collect())
    }
}
