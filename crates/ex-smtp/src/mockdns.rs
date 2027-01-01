//! A tiny authoritative DNS server on a loopback UDP port for tests: answers TXT, A, AAAA and MX queries
//! from a table, NXDOMAIN for unknown names, SERVFAIL for names marked broken. Point `[dns] external_dns_servers` (with `external_dns_adapter_enabled = false`)
//! at [`MockDns::addr`] and the resolver the server uses (Sender ID, block lists, MX lookups) talks to it.

use hickory_resolver::proto::{
    op::{Message, MessageType, OpCode, ResponseCode},
    rr::{
        Name, RData, Record, RecordType,
        rdata::{A, AAAA, MX, PTR, TXT},
    },
};
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
};
use tokio::net::UdpSocket;

#[derive(Default)]
struct Zone {
    records: HashMap<(String, RecordType), Vec<RData>>,
    broken: HashSet<String>,
    silent: HashSet<String>,
    queries: Vec<(String, RecordType)>,
}

#[derive(Clone)]
pub struct MockDns {
    pub addr: SocketAddr,
    zone: Arc<Mutex<Zone>>,
}

fn key(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

impl MockDns {
    pub async fn start() -> Self {
        // The resolvers are shared process-wide by server address and keep their answers: on the port of an earlier test's server,
        // this test would get that one's records.
        static USED: Mutex<Vec<u16>> = Mutex::new(Vec::new());
        let (sock, addr) = loop {
            let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let addr = sock.local_addr().unwrap();
            let mut used = USED.lock().unwrap();
            if !used.contains(&addr.port()) {
                used.push(addr.port());
                break (sock, addr);
            }
        };
        let zone: Arc<Mutex<Zone>> = Arc::default();
        let z = zone.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 4096];
            loop {
                let Ok((n, from)) = sock.recv_from(&mut buf).await else { return };
                let Ok(req) = Message::from_vec(&buf[..n]) else { continue };
                let mut resp = Message::response(req.metadata.id, OpCode::Query);
                resp.metadata.authoritative = true;
                resp.metadata.recursion_available = true;
                resp.metadata.recursion_desired = req.metadata.recursion_desired;
                for q in &req.queries {
                    resp.add_query(q.clone());
                }
                if let Some(q) = req.queries.first() {
                    let name = key(&q.name.to_utf8());
                    let mut z = z.lock().unwrap();
                    z.queries.push((name.clone(), q.query_type));
                    if z.silent.contains(&name) {
                        continue;
                    }
                    if z.broken.contains(&name) {
                        resp.metadata.response_code = ResponseCode::ServFail;
                    } else {
                        let known = z.records.keys().any(|(n, _)| *n == name);
                        if !known {
                            resp.metadata.response_code = ResponseCode::NXDomain;
                        }
                        if let Some(rd) = z.records.get(&(name, q.query_type)) {
                            for r in rd {
                                resp.add_answer(Record::from_rdata(q.name.clone(), 300, r.clone()));
                            }
                        }
                    }
                }
                debug_assert_eq!(resp.metadata.message_type, MessageType::Response);
                if let Ok(bytes) = resp.to_vec() {
                    let _ = sock.send_to(&bytes, from).await;
                }
            }
        });
        Self { addr, zone }
    }

    fn add(&self, name: &str, ty: RecordType, rd: RData) {
        self.zone.lock().unwrap().records.entry((key(name), ty)).or_default().push(rd);
    }

    /// A TXT record; values over 255 bytes are split into several strings like a real zone does.
    pub fn txt(&self, name: &str, value: &str) {
        let parts: Vec<&[u8]> = value.as_bytes().chunks(255).collect();
        self.add(name, RecordType::TXT, RData::TXT(TXT::try_new(parts.into_iter().map(Box::<[u8]>::from)).unwrap()));
    }

    /// Takes the TXT records of a name away; without other records there is no such name any more.
    pub fn remove_txt(&self, name: &str) {
        self.zone.lock().unwrap().records.remove(&(key(name), RecordType::TXT));
    }

    /// `value` instead of the TXT records the name has.
    pub fn replace_txt(&self, name: &str, value: &str) {
        self.remove_txt(name);
        self.txt(name, value);
    }

    pub fn a(&self, name: &str, ip: &str) {
        match ip.parse::<IpAddr>().unwrap() {
            IpAddr::V4(v4) => self.add(name, RecordType::A, RData::A(A(v4))),
            IpAddr::V6(v6) => self.add(name, RecordType::AAAA, RData::AAAA(AAAA(v6))),
        }
    }

    /// A PTR record (`name` is the full reverse name, e.g. `9.2.0.192.in-addr.arpa`).
    pub fn ptr(&self, name: &str, host: &str) {
        self.add(name, RecordType::PTR, RData::PTR(PTR(Name::from_ascii(format!("{}.", key(host))).unwrap())));
    }

    pub fn mx(&self, name: &str, preference: u16, host: &str) {
        self.add(name, RecordType::MX, RData::MX(MX::new(preference, Name::from_ascii(format!("{}.", key(host))).unwrap())));
    }

    /// Queries for `name` answer SERVFAIL (a DNS failure, not "no such record").
    pub fn break_name(&self, name: &str) {
        self.zone.lock().unwrap().broken.insert(key(name));
    }

    /// Queries for `name` get no answer at all (a dead or deliberately slow name server).
    pub fn silence(&self, name: &str) {
        self.zone.lock().unwrap().silent.insert(key(name));
    }

    /// Number of queries received for `name` (any type).
    pub fn query_count(&self, name: &str) -> usize {
        self.zone.lock().unwrap().queries.iter().filter(|(n, _)| *n == key(name)).count()
    }

    /// The configuration lines that make the server use this resolver.
    pub fn config(&self) -> String {
        format!("[dns]\nexternal_dns_adapter_enabled = false\nexternal_dns_servers = [\"{}\"]\n", self.addr)
    }
}
