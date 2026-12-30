//! `[ldap.sync]` against an in-process fake LDAP server that speaks enough of the protocol for it: bind, search with
//! a filter evaluator, the paged results control and AD's `member;range=` retrieval.

use ex_auth::{LdapAuth, sync::SyncError};
use ex_directory::{Directory, Options};
use ex_store::{AccountKind, Member, NewGroup, Source, Store};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

// ------------------------------------------------------------------------------ BER

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    match content.len() {
        n if n < 128 => out.push(n as u8),
        n if n < 256 => out.extend([0x81, n as u8]),
        n if n < 65536 => out.extend([0x82, (n >> 8) as u8, n as u8]),
        n => out.extend([0x83, (n >> 16) as u8, (n >> 8) as u8, n as u8]),
    }
    out.extend(content);
    out
}

fn split(buf: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *buf.first()?;
    let b1 = *buf.get(1)? as usize;
    let (len, off) = if b1 < 128 {
        (b1, 2)
    } else {
        let n = b1 & 0x7f;
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *buf.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let content = buf.get(off..off + len)?;
    Some((tag, content, &buf[off + len..]))
}

fn children(mut buf: &[u8]) -> Vec<(u8, &[u8])> {
    let mut v = Vec::new();
    while let Some((t, c, rest)) = split(buf) {
        v.push((t, c));
        buf = rest;
    }
    v
}

async fn read_message(s: &mut TcpStream) -> Option<Vec<u8>> {
    let mut head = vec![0u8; 2];
    s.read_exact(&mut head).await.ok()?;
    let mut total = head.clone();
    let len = if head[1] < 128 {
        head[1] as usize
    } else {
        let n = (head[1] & 0x7f) as usize;
        let mut lb = vec![0u8; n];
        s.read_exact(&mut lb).await.ok()?;
        total.extend(&lb);
        lb.iter().fold(0usize, |a, b| (a << 8) | *b as usize)
    };
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).await.ok()?;
    total.extend(body);
    Some(total)
}

fn int(v: usize) -> Vec<u8> {
    let b = v.to_be_bytes();
    let first = b.iter().position(|x| *x != 0).unwrap_or(7);
    let mut c = b[first..].to_vec();
    if c[0] & 0x80 != 0 {
        c.insert(0, 0);
    }
    tlv(0x02, &c)
}

fn to_usize(b: &[u8]) -> usize {
    b.iter().fold(0usize, |a, x| (a << 8) | *x as usize)
}

fn result_msg(op: u8, id: &[u8], rc: u8, diag: &str, controls: Option<Vec<u8>>) -> Vec<u8> {
    let mut r = tlv(0x0a, &[rc]);
    r.extend(tlv(0x04, b""));
    r.extend(tlv(0x04, diag.as_bytes()));
    let mut m = tlv(0x02, id);
    m.extend(tlv(op, &r));
    if let Some(c) = controls {
        m.extend(tlv(0xa0, &c));
    }
    tlv(0x30, &m)
}

fn entry_msg(id: &[u8], dn: &str, attrs: &[(String, Vec<Vec<u8>>)]) -> Vec<u8> {
    let mut list = Vec::new();
    for (name, vals) in attrs {
        let set: Vec<u8> = vals.iter().flat_map(|v| tlv(0x04, v)).collect();
        let mut a = tlv(0x04, name.as_bytes());
        a.extend(tlv(0x31, &set));
        list.extend(tlv(0x30, &a));
    }
    let mut e = tlv(0x04, dn.as_bytes());
    e.extend(tlv(0x30, &list));
    let mut m = tlv(0x02, id);
    m.extend(tlv(0x64, &e));
    tlv(0x30, &m)
}

// ------------------------------------------------------------------------------ the fake directory

#[derive(Clone, Default)]
struct E {
    dn: String,
    attrs: Vec<(String, Vec<Vec<u8>>)>,
}

impl E {
    fn new(dn: &str) -> E {
        E {
            dn: dn.into(),
            attrs: vec![],
        }
    }
    fn a(mut self, name: &str, vals: &[&str]) -> E {
        self.attrs.push((
            name.into(),
            vals.iter().map(|v| v.as_bytes().to_vec()).collect(),
        ));
        self
    }
    fn get(&self, name: &str) -> Option<&Vec<Vec<u8>>> {
        self.attrs
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    }
}

fn guid(n: u8) -> Vec<Vec<u8>> {
    vec![vec![
        0xf0 | (n & 0x0f),
        0xff,
        0x80,
        n,
        1,
        2,
        3,
        4,
        5,
        6,
        7,
        8,
        9,
        10,
        11,
        12,
    ]]
}

fn user(cn: &str, mail: &str, n: u8) -> E {
    let mut e = E::new(&format!("CN={cn},OU=People,DC=contoso,DC=com"))
        .a(
            "objectClass",
            &["top", "person", "organizationalPerson", "user"],
        )
        .a("objectCategory", &["person"])
        .a("cn", &[cn])
        .a("displayName", &[cn])
        .a("mail", &[mail]);
    e.attrs.push(("objectGUID".into(), guid(n)));
    e
}

fn group(cn: &str, mail: Option<&str>, members: &[&str], n: u8) -> E {
    let mut e = E::new(&format!("CN={cn},OU=Groups,DC=contoso,DC=com"))
        .a("objectClass", &["top", "group"])
        .a("objectCategory", &["group"])
        .a("cn", &[cn])
        .a("sAMAccountName", &[cn])
        .a("groupType", &["8"]);
    if let Some(m) = mail {
        e = e.a("mail", &[m]);
    }
    if !members.is_empty() {
        e = e.a("member", members);
    }
    e.attrs.push(("objectGUID".into(), guid(n)));
    e
}

fn dn_of(cn: &str, ou: &str) -> String {
    format!("CN={cn},OU={ou},DC=contoso,DC=com")
}

#[derive(Default)]
struct State {
    entries: Vec<E>,
    /// Answer every search with this LDAP result code.
    fail: Option<u8>,
    /// The same, for the lookup by `objectGUID` only.
    fail_lookup: Option<u8>,
    /// Values per `member` slice (AD: 1500).
    range: usize,
    paged_requests: usize,
    range_requests: usize,
}

struct Fake {
    port: u16,
    state: Arc<Mutex<State>>,
}

#[derive(Debug)]
enum F {
    And(Vec<F>),
    Or(Vec<F>),
    Not(Box<F>),
    Eq(String, Vec<u8>),
    Present(String),
    True,
}

fn parse_filter(tag: u8, c: &[u8]) -> F {
    match tag {
        0xa0 => F::And(
            children(c)
                .into_iter()
                .map(|(t, c)| parse_filter(t, c))
                .collect(),
        ),
        0xa1 => F::Or(
            children(c)
                .into_iter()
                .map(|(t, c)| parse_filter(t, c))
                .collect(),
        ),
        0xa2 => {
            let (t, c, _) = split(c).unwrap();
            F::Not(Box::new(parse_filter(t, c)))
        }
        0xa3 => {
            let ch = children(c);
            F::Eq(
                String::from_utf8_lossy(ch[0].1).to_lowercase(),
                ch[1].1.to_ascii_lowercase(),
            )
        }
        0x87 => F::Present(String::from_utf8_lossy(c).to_lowercase()),
        _ => F::True,
    }
}

fn eval(f: &F, e: &E) -> bool {
    match f {
        F::And(v) => v.iter().all(|f| eval(f, e)),
        F::Or(v) => v.iter().any(|f| eval(f, e)),
        F::Not(f) => !eval(f, e),
        F::Eq(a, v) => e
            .get(a)
            .is_some_and(|vals| vals.iter().any(|x| x.to_ascii_lowercase() == *v)),
        F::Present(a) => e.get(a).is_some(),
        F::True => true,
    }
}

impl Fake {
    async fn start(entries: Vec<E>) -> Fake {
        let state = Arc::new(Mutex::new(State {
            entries,
            range: 3,
            ..Default::default()
        }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let st = state.clone();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    return;
                };
                let st = st.clone();
                tokio::spawn(serve(sock, st));
            }
        });
        Fake { port, state }
    }
    fn set(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state.lock().unwrap());
    }
}

async fn serve(mut s: TcpStream, st: Arc<Mutex<State>>) {
    while let Some(msg) = read_message(&mut s).await {
        let Some((_, body, _)) = split(&msg) else {
            return;
        };
        let Some((_, id, rest)) = split(body) else {
            return;
        };
        let Some((op, content, after)) = split(rest) else {
            return;
        };
        let reply = match op {
            0x60 => result_msg(0x61, id, 0, "", None),
            0x63 => search(&st, id, content, after),
            0x42 => return,
            _ => result_msg(0x78, id, 2, "unsupported", None),
        };
        if s.write_all(&reply).await.is_err() {
            return;
        }
    }
}

fn search(st: &Arc<Mutex<State>>, id: &[u8], content: &[u8], controls: &[u8]) -> Vec<u8> {
    let mut g = st.lock().unwrap();
    if let Some(rc) = g.fail {
        return result_msg(0x65, id, rc, "forced failure", None);
    }
    let ch = children(content);
    let base = String::from_utf8_lossy(ch[0].1).to_lowercase();
    let scope = ch[1].1[0];
    let filter = parse_filter(ch[6].0, ch[6].1);
    if let Some(rc) = g.fail_lookup
        && matches!(&filter, F::Or(v) if matches!(v.first(), Some(F::Eq(a, _)) if a == "objectguid"))
    {
        return result_msg(0x65, id, rc, "forced failure", None);
    }
    let wanted: Vec<String> = children(ch[7].1)
        .into_iter()
        .map(|(_, a)| String::from_utf8_lossy(a).to_string())
        .collect();
    // paged results control: size and cookie (a decimal offset)
    let mut paging: Option<(usize, usize)> = None;
    if let Some((_, ctrls, _)) = split(controls) {
        for (_, c) in children(ctrls) {
            let parts = children(c);
            if parts
                .first()
                .is_some_and(|p| p.1 == b"1.2.840.113556.1.4.319")
            {
                let value = parts.last().unwrap().1;
                let (_, inner, _) = split(value).unwrap();
                let v = children(inner);
                let size = to_usize(v[0].1);
                let cookie = String::from_utf8_lossy(v[1].1)
                    .parse::<usize>()
                    .unwrap_or(0);
                paging = Some((size, cookie));
            }
        }
    }
    let hits: Vec<E> = g
        .entries
        .iter()
        .filter(|e| {
            if scope == 0 {
                e.dn.to_lowercase() == base
            } else {
                e.dn.to_lowercase().ends_with(&base)
            }
        })
        .filter(|e| eval(&filter, e))
        .cloned()
        .collect();
    let (start, end, next) = match paging {
        Some((size, cookie)) => {
            g.paged_requests += 1;
            let end = (cookie + size).min(hits.len());
            (cookie, end, (end < hits.len()).then_some(end))
        }
        None => (0, hits.len(), None),
    };
    let range = g.range;
    let mut out = Vec::new();
    for e in &hits[start.min(hits.len())..end] {
        let mut attrs: Vec<(String, Vec<Vec<u8>>)> = Vec::new();
        for w in &wanted {
            let lw = w.to_lowercase();
            if let Some(r) = lw.strip_prefix("member;range=") {
                g.range_requests += 1;
                let lo: usize = r.split('-').next().unwrap().parse().unwrap();
                if let Some(vals) = e.get("member") {
                    let hi = (lo + range).min(vals.len());
                    let tail = if hi == vals.len() {
                        "*".to_owned()
                    } else {
                        (hi - 1).to_string()
                    };
                    attrs.push((
                        format!("member;range={lo}-{tail}"),
                        vals[lo.min(vals.len())..hi].to_vec(),
                    ));
                }
            } else if lw == "member" {
                if let Some(vals) = e.get("member") {
                    if vals.len() > range {
                        attrs.push((
                            format!("member;range=0-{}", range - 1),
                            vals[..range].to_vec(),
                        ));
                    } else {
                        attrs.push(("member".into(), vals.clone()));
                    }
                }
            } else if let Some(v) = e.get(&lw) {
                attrs.push((w.clone(), v.clone()));
            }
        }
        out.extend(entry_msg(id, &e.dn, &attrs));
    }
    let ctrl = paging.map(|_| {
        let mut v = int(hits.len());
        v.extend(tlv(
            0x04,
            next.map(|n| n.to_string()).unwrap_or_default().as_bytes(),
        ));
        let mut c = tlv(0x04, b"1.2.840.113556.1.4.319");
        c.extend(tlv(0x04, &tlv(0x30, &v)));
        tlv(0x30, &c)
    });
    out.extend(result_msg(0x65, id, 0, "", ctrl));
    out
}

// ------------------------------------------------------------------------------ fixtures

struct Env {
    store: Store,
    _dir: tempfile::TempDir,
    fake: Fake,
    auth: LdapAuth,
    domains: Vec<String>,
}

/// What a domain controller answers about its forest: the RootDSE and the `crossRef` objects of `domains` domains
/// (the one of the configuration partition, which has no NetBIOS name, too).
fn forest(domains: usize) -> Vec<E> {
    const CONFIG: &str = "CN=Configuration,DC=contoso,DC=com";
    let mut v = vec![E::new("").a("objectClass", &["top"]).a("configurationNamingContext", &[CONFIG])];
    v.push(E::new(&format!("CN=Enterprise Configuration,CN=Partitions,{CONFIG}")).a("objectClass", &["top", "crossRef"]));
    for n in 0..domains {
        v.push(
            E::new(&format!("CN=D{n},CN=Partitions,{CONFIG}"))
                .a("objectClass", &["top", "crossRef"])
                .a("nETBIOSName", &[&format!("D{n}")])
                .a("dnsRoot", &[&format!("d{n}.com")]),
        );
    }
    v
}

/// Takes every object but the forest's own out of the directory.
fn no_objects(st: &mut State) {
    st.entries.retain(|x| x.dn.is_empty() || x.dn.contains("CN=Partitions"));
}

/// A port nothing listens on, and nothing will while the test runs: it stays bound. A port that is only looked up and
/// released can become the fake directory of a test running at the same time, which then answers for the missing one.
fn closed_port() -> u16 {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = socket.local_addr().unwrap().port();
    std::mem::forget(socket);
    port
}

/// One domain, and no global catalog.
async fn env_with(entries: Vec<E>, sync: &str) -> Env {
    env_forest(entries, sync, 1, closed_port()).await
}

async fn env_forest(mut entries: Vec<E>, sync: &str, domains: usize, gc: u16) -> Env {
    entries.extend(forest(domains));
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).await.unwrap();
    let fake = Fake::start(entries).await;
    let pw = dir.path().join("pw");
    std::fs::write(&pw, "svc-secret\n").unwrap();
    let toml = format!(
        "hostname = \"h\"\ndomains = [\"contoso.com\"]\n[ldap]\nurls = [\"ldap://localhost:{}\"]\nallow_plaintext = true\nbind_dn = \"CN=svc,DC=contoso,DC=com\"\nbind_password_file = {:?}\ngc_urls = [\"ldap://localhost:{gc}\"]\nbase_dn = \"DC=contoso,DC=com\"\nconnect_timeout_secs = 2\ntimeout_secs = 5\n[ldap.sync]\nenabled = true\npage_size = 10\n{sync}",
        fake.port,
        pw.display().to_string()
    );
    let cfg = ex_core::Config::from_toml(&toml).unwrap();
    let auth = LdapAuth::new(cfg.ldap.as_ref().unwrap()).unwrap();
    Env {
        store,
        _dir: dir,
        fake,
        auth,
        domains: cfg.domains,
    }
}

async fn env(entries: Vec<E>) -> Env {
    env_with(entries, "").await
}

impl Env {
    async fn sync(&self) -> ex_auth::sync::SyncSummary {
        self.auth
            .sync_directory(&self.store, &self.domains, false)
            .await
            .unwrap()
    }
    async fn mailbox(&self, addr: &str) -> i64 {
        self.store
            .create_account(addr, addr.split('@').next().unwrap(), None)
            .await
            .unwrap()
            .id
    }
    async fn group(&self, name: &str) -> ex_store::Group {
        self.store
            .group_by_name(name)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("no group {name}"))
    }
}

const ALICE: &str = "CN=Alice,OU=People,DC=contoso,DC=com";
const BOB: &str = "CN=Bob,OU=People,DC=contoso,DC=com";
const CAROL: &str = "CN=Carol,OU=People,DC=contoso,DC=com";

fn people() -> Vec<E> {
    vec![
        user("Alice", "alice@contoso.com", 1),
        user("Bob", "bob@contoso.com", 2),
        user("Carol", "carol@contoso.com", 3),
    ]
}

// ------------------------------------------------------------------------------ tests

#[tokio::test]
async fn group_is_created_updated_and_removed() {
    let mut entries = people();
    entries.push(group("sales", Some("sales@contoso.com"), &[ALICE, BOB], 10));
    // Not mail-enabled and security: not synchronised by default.
    entries.push(group("domain-admins", None, &[ALICE], 11));
    let e = env(entries).await;
    let (alice, bob) = (
        e.mailbox("alice@contoso.com").await,
        e.mailbox("bob@contoso.com").await,
    );
    // A local group and a local member of the AD group survive everything.
    let local = e
        .store
        .create_group(NewGroup {
            name: "local".into(),
            display_name: "Local".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    e.store
        .add_group_member(local.id, Member::Account(alice), Source::Local)
        .await
        .unwrap();

    let s = e.sync().await;
    assert_eq!(
        (
            s.groups_seen,
            s.groups_added,
            s.members_added,
            s.members_unresolved
        ),
        (1, 1, 2, 0),
        "{s}"
    );
    let sales = e.group("sales").await;
    assert_eq!(sales.source, Source::Ad);
    assert_eq!(sales.address.as_deref(), Some("sales@contoso.com"));
    assert_eq!(
        sales.ad_dn.as_deref(),
        Some("CN=sales,OU=Groups,DC=contoso,DC=com")
    );
    assert!(
        !sales.security,
        "groupType 0x8 is a universal distribution group"
    );
    assert!(
        e.store
            .group_by_name("domain-admins")
            .await
            .unwrap()
            .is_none()
    );
    let mut members: Vec<_> = e
        .store
        .group_members(sales.id)
        .await
        .unwrap()
        .into_iter()
        .map(|m| (m.member, m.source))
        .collect();
    members.sort_by_key(|m| m.0);
    assert_eq!(
        members,
        vec![
            (Member::Account(alice), Source::Ad),
            (Member::Account(bob), Source::Ad)
        ]
    );

    // A second run with no change in AD changes nothing.
    let s = e.sync().await;
    assert_eq!(
        (
            s.groups_added,
            s.groups_updated,
            s.groups_removed,
            s.members_added,
            s.members_removed
        ),
        (0, 0, 0, 0, 0),
        "{s}"
    );

    // Local member added to the AD group, then AD changes: bob leaves, display name and alias change, hidden.
    e.store
        .create_group(NewGroup {
            name: "x".into(),
            display_name: "x".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let carol = e.mailbox("carol@contoso.com").await;
    e.store
        .add_group_member(sales.id, Member::Account(carol), Source::Local)
        .await
        .unwrap();
    e.fake.set(|st| {
        let g = st
            .entries
            .iter_mut()
            .find(|x| x.dn.starts_with("CN=sales"))
            .unwrap();
        g.attrs.retain(|(n, _)| n != "member");
        g.attrs
            .push(("member".into(), vec![ALICE.as_bytes().to_vec()]));
        g.attrs
            .push(("displayName".into(), vec![b"Sales Team".to_vec()]));
        g.attrs.push((
            "proxyAddresses".into(),
            vec![
                b"SMTP:sales@contoso.com".to_vec(),
                b"smtp:sales-eu@contoso.com".to_vec(),
                b"x500:/o=x".to_vec(),
            ],
        ));
        g.attrs
            .push(("msExchHideFromAddressLists".into(), vec![b"TRUE".to_vec()]));
    });
    let s = e.sync().await;
    assert_eq!(
        (s.groups_updated, s.members_removed, s.members_added),
        (1, 1, 0),
        "{s}"
    );
    let sales = e.group("sales").await;
    assert_eq!(
        (sales.display_name.as_str(), sales.hidden),
        ("Sales Team", true)
    );
    assert_eq!(
        e.store.group_aliases(sales.id).await.unwrap(),
        vec!["sales-eu@contoso.com"]
    );
    let members: Vec<_> = e
        .store
        .group_members(sales.id)
        .await
        .unwrap()
        .into_iter()
        .map(|m| (m.member, m.source))
        .collect();
    assert!(
        members.contains(&(Member::Account(alice), Source::Ad))
            && members.contains(&(Member::Account(carol), Source::Local))
            && !members.iter().any(|m| m.0 == Member::Account(bob)),
        "{members:?}"
    );

    // The group disappears from AD: removed. The local group and its member stay.
    e.fake
        .set(|st| st.entries.retain(|x| !x.dn.starts_with("CN=sales")));
    // (another AD group keeps the "AD returned nothing" guard out of the way)
    e.fake.set(|st| {
        st.entries
            .push(group("other", Some("other@contoso.com"), &[], 12))
    });
    let s = e.sync().await;
    assert_eq!((s.groups_removed, s.groups_added), (1, 1), "{s}");
    assert!(e.store.group_by_name("sales").await.unwrap().is_none());
    assert_eq!(e.store.group_members(local.id).await.unwrap().len(), 1);
    assert!(
        e.store.group_by_name("x").await.unwrap().is_some(),
        "local groups are never touched"
    );
}

#[tokio::test]
async fn nested_groups_unresolved_members_and_contacts() {
    let mut entries = people();
    entries.push(
        E::new("CN=Ext,OU=Contacts,DC=contoso,DC=com")
            .a(
                "objectClass",
                &["top", "person", "organizationalPerson", "contact"],
            )
            .a("mail", &["ext@other.org"]),
    );
    let all = "CN=all,OU=Groups,DC=contoso,DC=com";
    let sales = "CN=sales,OU=Groups,DC=contoso,DC=com";
    entries.push(group(
        "sales",
        Some("sales@contoso.com"),
        &[ALICE, "CN=Ext,OU=Contacts,DC=contoso,DC=com"],
        10,
    ));
    // Carol has no exmail mailbox; "ghost" is not in AD at all; the security group has no mail, so it is not a recipient.
    entries.push(group(
        "all",
        Some("all@contoso.com"),
        &[
            sales,
            BOB,
            CAROL,
            "CN=ghost,OU=People,DC=contoso,DC=com",
            "CN=nomail,OU=Groups,DC=contoso,DC=com",
            all,
        ],
        11,
    ));
    entries.push(group("nomail", None, &[BOB], 12));
    let e = env(entries).await;
    let (alice, bob) = (
        e.mailbox("alice@contoso.com").await,
        e.mailbox("bob@contoso.com").await,
    );
    let ext = e
        .store
        .create_contact("ext@other.org", "Ext")
        .await
        .unwrap();
    let s = e.sync().await;
    assert_eq!(s.groups_added, 2, "{s}");
    assert_eq!(s.members_unresolved, 3, "carol, ghost, nomail: {s}");
    let (all_g, sales_g) = (e.group("all").await, e.group("sales").await);
    let m: Vec<Member> = e
        .store
        .group_members(all_g.id)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.member)
        .collect();
    assert!(
        m.contains(&Member::Group(sales_g.id)) && m.contains(&Member::Account(bob)),
        "{m:?}"
    );
    assert!(
        !m.contains(&Member::Group(all_g.id)),
        "a group is not its own member"
    );
    let m: Vec<Member> = e
        .store
        .group_members(sales_g.id)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.member)
        .collect();
    assert!(
        m.contains(&Member::Account(alice)) && m.contains(&Member::Contact(ext.id)),
        "{m:?}"
    );
    // Carol gets a mailbox later: the next run resolves her.
    let carol = e.mailbox("carol@contoso.com").await;
    let s = e.sync().await;
    assert_eq!((s.members_added, s.members_unresolved), (1, 2), "{s}");
    assert!(
        e.store
            .group_members(all_g.id)
            .await
            .unwrap()
            .iter()
            .any(|m| m.member == Member::Account(carol))
    );
}

#[tokio::test]
async fn security_groups_only_when_asked() {
    let mut entries = people();
    let mut sec = group("admins", None, &[ALICE], 10);
    sec.attrs.retain(|(n, _)| n != "groupType");
    sec.attrs
        .push(("groupType".into(), vec![b"-2147483646".to_vec()]));
    entries.push(sec);
    let e = env_with(entries, "sync_security_groups = true").await;
    e.mailbox("alice@contoso.com").await;
    let s = e.sync().await;
    assert_eq!(s.groups_added, 1, "{s}");
    let g = e.group("admins").await;
    assert!(g.security && g.address.is_none());
}

#[tokio::test]
async fn paging_and_ranged_member_retrieval() {
    let mut entries = Vec::new();
    let mut dns = Vec::new();
    for i in 0..25u8 {
        let cn = format!("User{i:02}");
        let mut u = user(&cn, &format!("user{i:02}@contoso.com"), 100 + i)
            .a("department", &["Sales"])
            .a("extensionAttribute3", &["x3"]);
        u.dn = dn_of(&cn, "People");
        dns.push(u.dn.clone());
        entries.push(u);
    }
    let refs: Vec<&str> = dns.iter().map(String::as_str).collect();
    entries.push(group("big", Some("big@contoso.com"), &refs, 10));
    let e = env(entries).await;
    let mut ids = Vec::new();
    for i in 0..25 {
        ids.push(e.mailbox(&format!("user{i:02}@contoso.com")).await);
    }
    let s = e.sync().await;
    assert_eq!(
        (s.users_seen, s.members_added, s.members_unresolved),
        (25, 25, 0),
        "{s}"
    );
    let paged = e.fake.state.lock().unwrap().paged_requests;
    assert!(
        paged > 3 + 1,
        "25 users at 10 per page is three pages, plus groups and contacts: {paged}"
    );
    assert!(
        e.fake.state.lock().unwrap().range_requests >= 7,
        "25 members in slices of 3 need range requests"
    );
    // Attributes arrived and dynamic group filters work on them.
    let attrs = e.store.attrs(ids[7]).await.unwrap();
    let get = |n: &str| {
        attrs
            .iter()
            .find(|a| a.name == n)
            .map(|a| (a.value.clone(), a.source))
    };
    assert_eq!(get("department"), Some(("Sales".into(), Source::Ad)));
    assert_eq!(get("custom_attribute_3"), Some(("x3".into(), Source::Ad)));
    let big = e.group("big").await;
    assert_eq!(e.store.group_members(big.id).await.unwrap().len(), 25);
    let dynamic = e
        .store
        .create_group(NewGroup {
            name: "sales-dyn".into(),
            address: Some("sales-dyn@contoso.com".into()),
            display_name: "d".into(),
            filter: Some("Department -eq 'Sales' -and CustomAttribute3 -eq 'x3'".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let snap = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::ZERO,
        },
    )
    .snapshot()
    .await
    .unwrap();
    assert_eq!(snap.expand_group(dynamic.id).accounts.len(), 25);
}

#[tokio::test]
async fn user_attributes_follow_ad_but_pinned_values_stay() {
    let mut entries = people();
    entries[0] = entries[0]
        .clone()
        .a("department", &["Sales"])
        .a("title", &["Boss"])
        .a("physicalDeliveryOfficeName", &["Oslo"])
        .a("manager", &[BOB])
        .a("msExchHideFromAddressLists", &["TRUE"])
        .a("employeeNumber", &["77"]);
    let e = env_with(
        entries,
        "[ldap.sync.attribute_map]\nemployee_number = \"employeeNumber\"\ntitle = \"\"\n",
    )
    .await;
    let alice = e.mailbox("alice@contoso.com").await;
    e.mailbox("bob@contoso.com").await;
    e.store
        .set_attr(alice, "office", "Bergen", Source::Local)
        .await
        .unwrap(); // pinned by an administrator
    e.store
        .set_attr(alice, "title", "Local title", Source::Local)
        .await
        .unwrap();
    let s = e.sync().await;
    assert!(s.attrs_set >= 3 && s.attrs_pinned >= 1, "{s}");
    assert_eq!(s.accounts_adopted, 2, "{s}");
    let attrs = e.store.attrs(alice).await.unwrap();
    let get = |n: &str| {
        attrs
            .iter()
            .find(|a| a.name == n)
            .map(|a| (a.value.clone(), a.source))
    };
    assert_eq!(get("department"), Some(("Sales".into(), Source::Ad)));
    assert_eq!(
        get("office"),
        Some(("Bergen".into(), Source::Local)),
        "the local value is pinned"
    );
    assert_eq!(
        get("title"),
        Some(("Local title".into(), Source::Local)),
        "title is dropped from the map"
    );
    assert_eq!(
        get("manager"),
        Some(("bob@contoso.com".into(), Source::Ad)),
        "DN -> address"
    );
    assert_eq!(
        get("employee_number"),
        Some(("77".into(), Source::Ad)),
        "attribute_map extends the built-in map"
    );
    let p = e.store.account_profile(alice).await.unwrap();
    assert_eq!((p.source, p.hidden), (Source::Ad, true));
    assert!(p.ad_guid.is_some() && p.ad_dn.as_deref() == Some(ALICE));
    // AD clears the value: the AD-owned attribute goes, the pinned one stays.
    e.fake.set(|st| {
        st.entries[0]
            .attrs
            .retain(|(n, _)| n != "department" && n != "physicalDeliveryOfficeName")
    });
    let s = e.sync().await;
    assert_eq!(s.attrs_cleared, 1, "{s}");
    let attrs = e.store.attrs(alice).await.unwrap();
    assert!(
        !attrs.iter().any(|a| a.name == "department") && attrs.iter().any(|a| a.name == "office")
    );
    // The user leaves AD: the mailbox is disconnected.
    e.fake
        .set(|st| st.entries.retain(|x| !x.dn.starts_with("CN=Alice")));
    let s = e.sync().await;
    assert_eq!(s.accounts_missing, 1, "{s}");
    assert!(e.store.account(alice).await.is_err());
    assert_eq!(missing(&e).await.len(), 1);
}

#[tokio::test]
async fn adopt_existing_can_be_turned_off_and_mailboxes_are_created_only_when_asked() {
    // Default: no mailbox is created, existing ones are adopted.
    let e = env(people()).await;
    e.mailbox("alice@contoso.com").await;
    let s = e.sync().await;
    assert_eq!((s.accounts_created, s.accounts_adopted), (0, 1), "{s}");
    assert!(
        e.store
            .account_by_address("bob@contoso.com")
            .await
            .unwrap()
            .is_none()
    );

    let e = env_with(people(), "adopt_existing = false").await;
    let alice = e.mailbox("alice@contoso.com").await;
    e.sync().await;
    assert_eq!(
        e.store.account_profile(alice).await.unwrap().source,
        Source::Local
    );

    // create_mailboxes = all
    let mut entries = people();
    entries.push(user("Outsider", "o@elsewhere.org", 9));
    let e = env_with(entries, "create_mailboxes = \"all\"").await;
    let s = e.sync().await;
    assert_eq!(
        s.accounts_created, 3,
        "the address outside the domains is skipped: {s}"
    );
    let bob = e
        .store
        .account_by_address("bob@contoso.com")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        e.store.account_profile(bob.id).await.unwrap().kind,
        AccountKind::User
    );
    assert_eq!(
        ex_auth::auth_setting(&e.store, bob.id)
            .await
            .unwrap()
            .unwrap()
            .source,
        ex_core::config::AuthSource::Ldap
    );
    assert!(bob.password_hash.is_none());

    // create_mailboxes = group:<DN>
    let mut entries = people();
    let mut alice_in = entries[0].clone();
    alice_in.attrs.push((
        "memberOf".into(),
        vec![b"CN=Mailboxes,OU=Groups,DC=contoso,DC=com".to_vec()],
    ));
    entries[0] = alice_in;
    let e = env_with(
        entries,
        "create_mailboxes = \"group:CN=Mailboxes,OU=Groups,DC=contoso,DC=com\"",
    )
    .await;
    let s = e.sync().await;
    assert_eq!(s.accounts_created, 1, "{s}");
    assert!(
        e.store
            .account_by_address("alice@contoso.com")
            .await
            .unwrap()
            .is_some()
            && e.store
                .account_by_address("bob@contoso.com")
                .await
                .unwrap()
                .is_none()
    );
}

#[tokio::test]
async fn a_failed_sync_keeps_the_last_state() {
    let mut entries = people();
    entries.push(group("sales", Some("sales@contoso.com"), &[ALICE, BOB], 10));
    let e = env(entries).await;
    e.mailbox("alice@contoso.com").await;
    e.mailbox("bob@contoso.com").await;
    e.sync().await;
    let before = e.store.directory_generation().await.unwrap();

    // The directory answers with an error (also half way through: the first search fails).
    e.fake.set(|st| st.fail = Some(1));
    let err = e
        .auth
        .sync_directory(&e.store, &e.domains, false)
        .await
        .unwrap_err();
    assert!(matches!(err, SyncError::Directory(_)), "{err}");
    assert_eq!(
        e.store.directory_generation().await.unwrap(),
        before,
        "nothing was written"
    );
    assert_eq!(
        e.store
            .group_members(e.group("sales").await.id)
            .await
            .unwrap()
            .len(),
        2
    );

    // The directory is gone.
    // (a closed port is tested with a second configuration)
    let dir = tempfile::tempdir().unwrap();
    let closed_port = closed_port();
    let pw = dir.path().join("pw");
    std::fs::write(&pw, "x\n").unwrap();
    let cfg = ex_core::Config::from_toml(&format!(
        "hostname = \"h\"\n[ldap]\nurls = [\"ldap://localhost:{closed_port}\"]\nallow_plaintext = true\nbind_dn = \"CN=svc,DC=c\"\nbind_password_file = {:?}\nbase_dn = \"DC=c\"\nconnect_timeout_secs = 1\n[ldap.sync]\nenabled = true\n",
        pw.display().to_string()
    ))
    .unwrap();
    let down = LdapAuth::new(cfg.ldap.as_ref().unwrap()).unwrap();
    assert!(matches!(
        down.sync_directory(&e.store, &[], false).await,
        Err(SyncError::Directory(_))
    ));
    assert_eq!(
        e.store
            .group_members(e.group("sales").await.id)
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn an_empty_group_answer_does_not_wipe_groups_and_conflicts_are_skipped() {
    let mut entries = people();
    entries.push(group("sales", Some("sales@contoso.com"), &[ALICE], 10));
    entries.push(group("it", Some("it@contoso.com"), &[], 11));
    let e = env(entries).await;
    e.mailbox("alice@contoso.com").await;
    // A local group already owns the name "it" and a mailbox the group's address.
    e.store
        .create_group(NewGroup {
            name: "it".into(),
            display_name: "local it".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let s = e.sync().await;
    assert_eq!((s.groups_added, s.conflicts), (1, 1), "{s}");
    assert_eq!(e.group("it").await.source, Source::Local);
    e.fake
        .set(|st| st.entries.retain(|x| !x.dn.contains("OU=Groups")));
    let s = e.sync().await;
    assert_eq!(s.groups_removed, 0, "{s}");
    assert!(e.store.group_by_name("sales").await.unwrap().is_some());
}

#[tokio::test]
async fn dry_run_writes_nothing() {
    let mut entries = people();
    entries[0] = entries[0].clone().a("department", &["Sales"]);
    entries.push(group("sales", Some("sales@contoso.com"), &[ALICE, BOB], 10));
    let e = env_with(entries, "create_mailboxes = \"all\"").await;
    let alice = e.mailbox("alice@contoso.com").await;
    let before = e.store.directory_generation().await.unwrap();
    let s = e
        .auth
        .sync_directory(&e.store, &e.domains, true)
        .await
        .unwrap();
    assert!(
        s.dry_run
            && s.groups_added == 1
            && s.accounts_created == 2
            && s.attrs_set == 1
            && s.members_added >= 1,
        "{s}"
    );
    assert_eq!(e.store.directory_generation().await.unwrap(), before);
    assert!(e.store.groups().await.unwrap().is_empty());
    assert!(e.store.attrs(alice).await.unwrap().is_empty());
    assert!(
        e.store
            .account_by_address("bob@contoso.com")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        e.store.account_profile(alice).await.unwrap().source,
        Source::Local
    );
}

#[tokio::test]
async fn mail_to_a_synced_group_reaches_its_members() {
    let mut entries = people();
    entries.push(group(
        "everyone",
        Some("everyone@contoso.com"),
        &["CN=sales,OU=Groups,DC=contoso,DC=com", CAROL],
        11,
    ));
    entries.push(group("sales", None, &[ALICE, BOB], 10).a("mail", &["sales@contoso.com"]));
    let e = env(entries).await;
    let (alice, bob, carol) = (
        e.mailbox("alice@contoso.com").await,
        e.mailbox("bob@contoso.com").await,
        e.mailbox("carol@contoso.com").await,
    );
    e.sync().await;
    let dir = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::ZERO,
        },
    );
    // The route is what SMTP delivery uses for every recipient address.
    let d = dir.route(&["everyone@contoso.com"]).await.unwrap();
    assert_eq!(d.accounts, vec![alice, bob, carol]);
    assert_eq!(
        dir.route(&["sales@contoso.com"]).await.unwrap().accounts,
        vec![alice, bob]
    );
    // After AD drops bob from sales, the directory cache sees the change on its own.
    e.fake.set(|st| {
        let g = st
            .entries
            .iter_mut()
            .find(|x| x.dn.starts_with("CN=sales"))
            .unwrap();
        g.attrs.retain(|(n, _)| n != "member");
        g.attrs
            .push(("member".into(), vec![ALICE.as_bytes().to_vec()]));
    });
    e.sync().await;
    assert_eq!(
        dir.route(&["everyone@contoso.com"]).await.unwrap().accounts,
        vec![alice, carol]
    );
}

// ------------------------------------------------------------------------------ lists, primary group, x500, mailbox kind

/// A domain SID `S-1-5-21-1-2-3-<rid>` in its binary form.
fn sid(rid: u32) -> Vec<Vec<u8>> {
    let mut b = vec![1u8, 5, 0, 0, 0, 0, 0, 5];
    for sub in [21u32, 1, 2, 3, rid] {
        b.extend(sub.to_le_bytes());
    }
    vec![b]
}

#[tokio::test]
async fn owners_and_sender_lists_follow_ad() {
    use ex_store::{GroupList, Trustee};
    let mut entries = people();
    let team = "CN=team,OU=Groups,DC=contoso,DC=com";
    entries.push(group("staff", Some("staff@contoso.com"), &[ALICE], 11));
    let mut sales = group("sales", Some("sales@contoso.com"), &[BOB], 10)
        .a("managedBy", &[ALICE])
        .a("msExchCoManagedByLink", &[BOB, ALICE])
        .a("authOrig", &[CAROL])
        .a(
            "dLMemSubmitPerms",
            &["CN=staff,OU=Groups,DC=contoso,DC=com"],
        )
        .a("unauthOrig", &[BOB, "CN=gone,OU=People,DC=contoso,DC=com"])
        .a("dLMemRejectPerms", &[team]);
    entries.push(group("team", Some("team@contoso.com"), &[CAROL], 12));
    sales
        .attrs
        .push(("description".into(), vec![b"x".to_vec()]));
    entries.push(sales);
    let e = env(entries).await;
    let (alice, bob, carol) = (
        e.mailbox("alice@contoso.com").await,
        e.mailbox("bob@contoso.com").await,
        e.mailbox("carol@contoso.com").await,
    );
    let s = e.sync().await;
    let (sales, staff, team) = (
        e.group("sales").await,
        e.group("staff").await,
        e.group("team").await,
    );
    let list = |g: i64, l| {
        let st = e.store.clone();
        async move { st.group_list(g, l).await.unwrap() }
    };
    assert_eq!(
        list(sales.id, GroupList::Owner).await,
        vec![Trustee::Account(alice), Trustee::Account(bob)]
    );
    assert_eq!(
        list(sales.id, GroupList::Accept).await,
        vec![Trustee::Account(carol), Trustee::Group(staff.id)]
    );
    assert_eq!(
        list(sales.id, GroupList::Reject).await,
        vec![Trustee::Account(bob), Trustee::Group(team.id)]
    );
    assert_eq!(s.group_lists_updated, 1);
    assert_eq!(
        s.members_unresolved, 1,
        "the rejected sender with no mailbox"
    );

    // The delivery restriction uses the synchronised lists (ex_directory enforces them).
    let dir = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::ZERO,
        },
    );
    let snap = dir.snapshot().await.unwrap();
    let from = |a: i64| ex_directory::SenderContext {
        account: Some(a),
        authenticated: true,
        ..Default::default()
    };
    assert!(snap.check_group_delivery(sales.id, from(carol)).is_ok());
    assert!(
        snap.check_group_delivery(sales.id, from(bob)).is_err(),
        "bob is rejected"
    );
    assert!(
        snap.check_group_delivery(sales.id, from(alice)).is_ok(),
        "alice is a member of the accepted group staff"
    );

    // AD changes the lists: the next run follows; a second run changes nothing.
    e.fake.set(|st| {
        let g = st
            .entries
            .iter_mut()
            .find(|x| x.dn.starts_with("CN=sales"))
            .unwrap();
        g.attrs.retain(|(n, _)| {
            !matches!(
                n.as_str(),
                "unauthOrig" | "dLMemRejectPerms" | "managedBy" | "msExchCoManagedByLink"
            )
        });
    });
    assert_eq!(e.sync().await.group_lists_updated, 1);
    assert!(
        list(sales.id, GroupList::Reject).await.is_empty()
            && list(sales.id, GroupList::Owner).await.is_empty()
    );
    assert_eq!(e.sync().await.group_lists_updated, 0);
}

#[tokio::test]
async fn an_accept_list_that_resolves_to_nobody_is_not_turned_into_everybody() {
    use ex_store::{GroupList, Trustee};
    let mut entries = people();
    entries.push(group("sales", Some("sales@contoso.com"), &[BOB], 10).a("authOrig", &[CAROL]));
    let e = env(entries).await;
    // Carol has no mailbox here: her entry does not resolve. The list an administrator set stays.
    let (alice, _bob) = (
        e.mailbox("alice@contoso.com").await,
        e.mailbox("bob@contoso.com").await,
    );
    e.sync().await;
    let sales = e.group("sales").await;
    assert!(
        e.store
            .group_list(sales.id, GroupList::Accept)
            .await
            .unwrap()
            .is_empty()
    );
    e.store
        .add_group_list(sales.id, GroupList::Accept, Trustee::Account(alice))
        .await
        .unwrap();
    e.sync().await;
    assert_eq!(
        e.store
            .group_list(sales.id, GroupList::Accept)
            .await
            .unwrap(),
        vec![Trustee::Account(alice)]
    );
}

#[tokio::test]
async fn the_object_sid_of_a_user_is_kept_as_a_string() {
    let mut entries = people();
    entries[0].attrs.push(("objectSid".into(), sid(1200)));
    let e = env(entries).await;
    let alice = e.mailbox("alice@contoso.com").await;
    let bob = e.mailbox("bob@contoso.com").await;
    e.sync().await;
    let get = |attrs: &[ex_store::Attr]| attrs.iter().find(|a| a.name == ex_store::attrs::OBJECT_SID).map(|a| a.value.clone());
    assert_eq!(get(&e.store.attrs(alice).await.unwrap()).as_deref(), Some("S-1-5-21-1-2-3-1200"));
    assert_eq!(get(&e.store.attrs(bob).await.unwrap()), None);
}

/// The logon name and `pwdLastSet` of a user: what Kerberos finds the mailbox by, and what ends web sessions at a password change.
#[tokio::test]
async fn logon_name_and_password_change_follow_ad() {
    let mut entries = people();
    entries[0] = entries[0].clone().a("sAMAccountName", &["asmith"]).a("pwdLastSet", &["133800000000000000"]);
    let e = env(entries).await;
    let alice = e.mailbox("alice@contoso.com").await;
    let bob = e.mailbox("bob@contoso.com").await;
    let version = |id: i64| {
        let st = e.store.clone();
        async move { st.password_version(&st.account(id).await.unwrap()).await.unwrap() }
    };
    assert_eq!(version(alice).await, None);
    e.sync().await;
    let named = e.store.accounts_by_ad_logon_name("ASmith").await.unwrap();
    assert_eq!(named.iter().map(|a| a.id).collect::<Vec<_>>(), [alice]);
    assert_eq!((e.store.ad_logon_name(bob).await.unwrap(), version(bob).await), (None, None));
    let before = version(alice).await;
    assert!(before.is_some());
    e.sync().await;
    assert_eq!(version(alice).await, before, "nothing changed in AD");
    e.fake.set(|st| {
        for (n, v) in &mut st.entries[0].attrs {
            if n == "pwdLastSet" {
                *v = vec![b"133900000000000000".to_vec()];
            }
        }
    });
    e.sync().await;
    assert_ne!(version(alice).await, before);
}

#[tokio::test]
async fn primary_group_id_makes_a_user_a_member() {
    let mut entries = people();
    let mut staff = group("staff", Some("staff@contoso.com"), &[BOB], 11);
    staff.attrs.push(("objectSid".into(), sid(1105)));
    entries.push(staff);
    entries[0].attrs.push(("objectSid".into(), sid(1200)));
    entries[0]
        .attrs
        .push(("primaryGroupID".into(), vec![b"1105".to_vec()]));
    // The same RID, but a user of another domain (other SID prefix) is no member.
    let mut other = sid(1201);
    other[0][12] = 99;
    entries[2].attrs.push(("objectSid".into(), other));
    entries[2]
        .attrs
        .push(("primaryGroupID".into(), vec![b"1105".to_vec()]));
    let e = env(entries).await;
    let (alice, bob, carol) = (
        e.mailbox("alice@contoso.com").await,
        e.mailbox("bob@contoso.com").await,
        e.mailbox("carol@contoso.com").await,
    );
    e.sync().await;
    let staff = e.group("staff").await;
    let members: Vec<Member> = e
        .store
        .group_members(staff.id)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.member)
        .collect();
    assert!(
        members.contains(&Member::Account(alice)) && members.contains(&Member::Account(bob)),
        "{members:?}"
    );
    assert!(!members.contains(&Member::Account(carol)));
}

#[tokio::test]
async fn x500_addresses_are_kept_and_resolve_the_recipient() {
    let mut entries = people();
    entries[0] = entries[0].clone().a(
        "proxyAddresses",
        &[
            "SMTP:alice@contoso.com",
            "x500:/o=Old/ou=First/cn=Recipients/cn=alice",
            "X500:/o=Old/ou=First/cn=Recipients/cn=Alice",
            "x500:not-a-dn",
        ],
    );
    entries.push(group("sales", Some("sales@contoso.com"), &[ALICE], 10).a(
        "proxyAddresses",
        &[
            "SMTP:sales@contoso.com",
            "x500:/o=Old/cn=Recipients/cn=sales",
        ],
    ));
    let e = env(entries).await;
    let alice = e.mailbox("alice@contoso.com").await;
    e.sync().await;
    let attr = e
        .store
        .attrs(alice)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "x500_addresses")
        .unwrap();
    assert_eq!(attr.value, "/o=Old/ou=First/cn=Recipients/cn=alice");
    assert_eq!(attr.source, Source::Ad);
    // Not an SMTP address of the mailbox.
    assert_eq!(
        e.store.addresses(alice).await.unwrap(),
        Vec::<String>::new()
    );
    let dir = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::ZERO,
        },
    );
    let snap = dir.snapshot().await.unwrap();
    assert!(
        matches!(snap.resolve("x500:/o=Old/ou=First/cn=Recipients/cn=ALICE"), Some(ex_directory::Recipient::Mailbox(a)) if a.id == alice)
    );
    assert!(matches!(
        snap.resolve("X500:/o=Old/cn=Recipients/cn=sales"),
        Some(ex_directory::Recipient::Group(_))
    ));
    // Gone from AD, gone here.
    e.fake.set(|st| {
        let u = st
            .entries
            .iter_mut()
            .find(|x| x.dn.starts_with("CN=Alice"))
            .unwrap();
        u.attrs.retain(|(n, _)| n != "proxyAddresses");
    });
    e.sync().await;
    assert!(
        e.store
            .attrs(alice)
            .await
            .unwrap()
            .iter()
            .all(|a| a.name != "x500_addresses")
    );
}

#[tokio::test]
async fn ad_legacy_exchange_dn_becomes_an_x500_address() {
    const OLD: &str = "/o=Contoso/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=0123abcd-alice";
    let mut entries = people();
    entries[0] = entries[0].clone().a("legacyExchangeDN", &[OLD]).a(
        "proxyAddresses",
        &[
            "SMTP:alice@contoso.com",
            &format!("x500:{}", OLD.to_ascii_uppercase()),
        ],
    );
    // Bob: the AD value is the DN exmail derives itself, so nothing is added.
    entries[1] = entries[1].clone().a(
        "legacyExchangeDN",
        &[&ex_core::ids::legacy_dn("bob@contoso.com")],
    );
    entries.push(group("sales", Some("sales@contoso.com"), &[ALICE], 10).a(
        "legacyExchangeDN",
        &["/o=Contoso/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=sales"],
    ));
    let e = env(entries).await;
    let alice = e.mailbox("alice@contoso.com").await;
    let bob = e.mailbox("bob@contoso.com").await;
    e.sync().await;
    let attr = e
        .store
        .attrs(alice)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "x500_addresses")
        .unwrap();
    // Already present as a proxy address (other case): kept once.
    assert_eq!(attr.value.to_ascii_lowercase(), OLD.to_ascii_lowercase());
    assert_eq!(attr.source, Source::Ad);
    assert!(
        e.store
            .attrs(bob)
            .await
            .unwrap()
            .iter()
            .all(|a| a.name != "x500_addresses")
    );
    let dir = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::ZERO,
        },
    );
    let snap = dir.snapshot().await.unwrap();
    assert!(
        matches!(snap.resolve_legacy_dn(OLD), Some(ex_directory::Recipient::Mailbox(a)) if a.id == alice)
    );
    assert!(matches!(
        snap.resolve_legacy_dn(
            "/o=Contoso/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=SALES"
        ),
        Some(ex_directory::Recipient::Group(_))
    ));
    assert!(
        matches!(snap.resolve_legacy_dn(&ex_core::ids::legacy_dn("bob@contoso.com")), Some(ex_directory::Recipient::Mailbox(a)) if a.id == bob)
    );
}

#[tokio::test]
async fn recipient_type_details_decides_the_kind_of_a_mailbox() {
    let mut entries = people();
    entries[0] = entries[0].clone().a("msExchRecipientTypeDetails", &["4"]); // SharedMailbox
    entries[1] = entries[1].clone().a("msExchRecipientTypeDetails", &["16"]); // RoomMailbox
    entries.push(user("Dave", "dave@contoso.com", 4).a("msExchRecipientTypeDetails", &["32"]));
    entries
        .push(user("Erin", "erin@contoso.com", 5).a("msExchRecipientTypeDetails", &["2147483648"])); // remote: unchanged
    let e = env_with(entries, "create_mailboxes = \"all\"\n").await;
    let (alice, bob) = (
        e.mailbox("alice@contoso.com").await,
        e.mailbox("bob@contoso.com").await,
    );
    let erin = e.mailbox("erin@contoso.com").await;
    let s = e.sync().await;
    let kind = |id: i64| {
        let st = e.store.clone();
        async move { st.account_profile(id).await.unwrap().kind }
    };
    assert_eq!(kind(alice).await, AccountKind::Shared);
    assert_eq!(kind(bob).await, AccountKind::Room);
    assert_eq!(kind(erin).await, AccountKind::User);
    // A mailbox the sync creates has its kind from the start, and no password login.
    let dave = e
        .store
        .account_by_address("dave@contoso.com")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kind(dave.id).await, AccountKind::Equipment);
    assert_eq!(s.accounts_created, 2, "dave and carol");
    // AD turns the shared mailbox into a regular one again.
    e.fake.set(|st| {
        let u = st
            .entries
            .iter_mut()
            .find(|x| x.dn.starts_with("CN=Alice"))
            .unwrap();
        u.attrs.retain(|(n, _)| n != "msExchRecipientTypeDetails");
        u.attrs
            .push(("msExchRecipientTypeDetails".into(), vec![b"1".to_vec()]));
    });
    e.sync().await;
    assert_eq!(kind(alice).await, AccountKind::User);
}

#[tokio::test]
async fn many_long_x500_addresses_are_all_kept() {
    let dns: Vec<String> = (0..12).map(|i| format!("/o=Old{i}/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=alice-{}", "x".repeat(80))).collect();
    let mut proxies: Vec<String> = vec!["SMTP:alice@contoso.com".into()];
    proxies.extend(dns.iter().map(|d| format!("x500:{d}")));
    let refs: Vec<&str> = proxies.iter().map(String::as_str).collect();
    let mut entries = people();
    entries[0] = entries[0].clone().a("proxyAddresses", &refs);
    entries
        .push(group("sales", Some("sales@contoso.com"), &[ALICE], 10).a("proxyAddresses", &refs));
    let e = env(entries).await;
    let alice = e.mailbox("alice@contoso.com").await;
    e.sync().await;
    let attr = e
        .store
        .attrs(alice)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "x500_addresses")
        .unwrap();
    assert!(attr.value.len() > 1024);
    assert_eq!(attr.value.split('\n').count(), 12);
    let g = e
        .store
        .groups()
        .await
        .unwrap()
        .into_iter()
        .find(|g| g.name.eq_ignore_ascii_case("sales"))
        .unwrap();
    let ga = e
        .store
        .group_attrs(g.id)
        .await
        .unwrap()
        .into_iter()
        .find(|a| a.name == "x500_addresses")
        .unwrap();
    assert_eq!(ga.value.split('\n').count(), 12);
}

// ------------------------------------------------------------------------------ dynamic distribution groups

fn dynamic(cn: &str, mail: &str, filter: Option<&str>, container: &str, n: u8) -> E {
    let mut e = E::new(&format!("CN={cn},OU=Groups,DC=contoso,DC=com"))
        .a("objectClass", &["top", "msExchDynamicDistributionList"])
        .a("cn", &[cn])
        .a("displayName", &[&format!("{cn} (dynamic)")])
        .a("mail", &[mail])
        .a("msExchDynamicDLBaseDN", &[container])
        .a(
            "msExchDynamicDLFilter",
            &["(&(objectCategory=person)(objectClass=user))"],
        );
    if let Some(f) = filter {
        e = e.a("msExchQueryFilter", &[f]);
    }
    e.attrs.push(("objectGUID".into(), guid(n)));
    e
}

const SALES_FILTER: &str = "((Department -eq 'Sales') -and (-not(Name -like 'SystemMailbox{*')) -and (-not(RecipientTypeDetailsValue -eq 'ArbitrationMailbox')))";

async fn dynamic_env(entries: Vec<E>) -> (Env, Vec<i64>) {
    let e = env(entries).await;
    let ids = vec![
        e.mailbox("alice@contoso.com").await,
        e.mailbox("bob@contoso.com").await,
        e.mailbox("carol@contoso.com").await,
    ];
    (e, ids)
}

fn staff() -> Vec<E> {
    vec![
        user("Alice", "alice@contoso.com", 1).a("department", &["Sales"]),
        user("Bob", "bob@contoso.com", 2).a("department", &["Sales"]),
        user("Carol", "carol@contoso.com", 3).a("department", &["Engineering"]),
    ]
}

#[tokio::test]
async fn dynamic_groups_sync_with_their_properties_and_expand_at_delivery() {
    use ex_store::{GroupList, Trustee};
    let mut entries = staff();
    // A group that stays, so the removal below is not mistaken for a wrong filter (an empty answer keeps everything).
    entries.push(group("staff", Some("staff@contoso.com"), &[ALICE], 11));
    entries.push(
        dynamic(
            "salesdl",
            "salesdl@contoso.com",
            Some(SALES_FILTER),
            "OU=People,DC=contoso,DC=com",
            20,
        )
        .a(
            "proxyAddresses",
            &[
                "SMTP:salesdl@contoso.com",
                "smtp:sales-all@contoso.com",
                "x500:/o=Old/cn=salesdl",
            ],
        )
        .a("msExchHideFromAddressLists", &["TRUE"])
        .a("managedBy", &[CAROL])
        .a("authOrig", &[ALICE]),
    );
    let (e, ids) = dynamic_env(entries).await;
    let s = e.sync().await;
    assert_eq!((s.groups_added, s.groups_seen), (2, 2), "{s}");
    let g = e.group("salesdl").await;
    assert!(g.is_dynamic());
    assert_eq!(
        (
            g.source,
            g.hidden,
            g.display_name.as_str(),
            g.address.as_deref()
        ),
        (
            Source::Ad,
            true,
            "salesdl (dynamic)",
            Some("salesdl@contoso.com")
        )
    );
    assert_eq!(g.filter.as_deref(), Some(SALES_FILTER));
    assert_eq!(
        e.store.group_aliases(g.id).await.unwrap(),
        vec!["sales-all@contoso.com".to_string()]
    );
    assert_eq!(
        e.store.group_list(g.id, GroupList::Owner).await.unwrap(),
        vec![Trustee::Account(ids[2])]
    );
    assert_eq!(
        e.store.group_list(g.id, GroupList::Accept).await.unwrap(),
        vec![Trustee::Account(ids[0])]
    );
    // Delivery: the filter selects Alice and Bob (Carol is Engineering). Sender restriction (Alice only) is enforced
    // by the existing group delivery check, so route() is looked at through the expansion.
    let dir = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::ZERO,
        },
    );
    let snap = dir.snapshot().await.unwrap();
    assert_eq!(
        snap.expand_group(g.id)
            .accounts
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![ids[0], ids[1]]
    );
    assert_eq!(
        dir.route(&["sales-all@contoso.com"])
            .await
            .unwrap()
            .accounts,
        vec![ids[0], ids[1]]
    );
    // AD changes the filter and the container: the group follows.
    e.fake.set(|st| {
        let g = st
            .entries
            .iter_mut()
            .find(|x| x.dn.starts_with("CN=salesdl"))
            .unwrap();
        g.attrs
            .retain(|(n, _)| n != "msExchQueryFilter" && n != "msExchDynamicDLBaseDN");
        g.attrs.push((
            "msExchQueryFilter".into(),
            vec![b"Department -eq 'Engineering'".to_vec()],
        ));
        g.attrs.push((
            "msExchDynamicDLBaseDN".into(),
            vec![b"DC=contoso,DC=com".to_vec()],
        ));
    });
    let s = e.sync().await;
    assert_eq!((s.groups_updated, s.groups_added), (1, 0), "{s}");
    let snap = dir.snapshot().await.unwrap();
    assert_eq!(
        snap.expand_group(g.id)
            .accounts
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![ids[2]]
    );
    // Removed in AD: removed here.
    e.fake
        .set(|st| st.entries.retain(|x| !x.dn.starts_with("CN=salesdl")));
    e.sync().await;
    assert!(e.store.group_by_name("salesdl").await.unwrap().is_none());
}

#[tokio::test]
async fn a_dynamic_group_only_reaches_recipients_below_its_container() {
    let mut entries = staff();
    // Bob moved to another OU: the group's container is OU=People.
    entries[1].dn = dn_of("Bob", "Remote");
    entries.push(dynamic(
        "salesdl",
        "salesdl@contoso.com",
        Some("Department -eq 'Sales'"),
        "OU=People,DC=contoso,DC=com",
        20,
    ));
    entries.push(dynamic(
        "everywhere",
        "everywhere@contoso.com",
        Some("Department -eq 'Sales'"),
        "DC=contoso,DC=com",
        21,
    ));
    let (e, ids) = dynamic_env(entries).await;
    e.sync().await;
    let snap = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::ZERO,
        },
    )
    .snapshot()
    .await
    .unwrap();
    assert_eq!(
        snap.expand_group(e.group("salesdl").await.id)
            .accounts
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![ids[0]]
    );
    assert_eq!(
        snap.expand_group(e.group("everywhere").await.id)
            .accounts
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![ids[0], ids[1]]
    );
}

#[tokio::test]
async fn a_dynamic_group_with_a_filter_exmail_cannot_use_still_syncs_and_expands_to_nothing() {
    let mut entries = staff();
    // An empty filter (`CheckEmptyLdapRecipientFilter`) or one that does not parse expands to nothing.
    entries.push(dynamic(
        "nofilter",
        "nofilter@contoso.com",
        None,
        "DC=contoso,DC=com",
        20,
    ));
    entries.push(dynamic(
        "broken",
        "broken@contoso.com",
        Some("Department -eq"),
        "DC=contoso,DC=com",
        21,
    ));
    let (e, _) = dynamic_env(entries).await;
    let s = e.sync().await;
    assert_eq!(s.groups_added, 2, "{s}");
    let snap = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::ZERO,
        },
    )
    .snapshot()
    .await
    .unwrap();
    for n in ["nofilter", "broken"] {
        let g = e.group(n).await;
        assert!(g.is_dynamic(), "{n}");
        assert!(snap.expand_group(g.id).accounts.is_empty(), "{n}");
    }
    assert!(snap.filter_error(e.group("broken").await.id).is_some());
}

const EXT_DN: &str = "CN=Ext,OU=Contacts,DC=contoso,DC=com";

fn ad_contact(cn: &str, target: &str, n: u8) -> E {
    let mut e = E::new(&format!("CN={cn},OU=Contacts,DC=contoso,DC=com"))
        .a(
            "objectClass",
            &["top", "person", "organizationalPerson", "contact"],
        )
        .a("cn", &[cn])
        .a("displayName", &[&format!("{cn} External")])
        .a("targetAddress", &[&format!("SMTP:{target}")])
        .a("mailNickname", &["ext-nick"])
        .a("department", &["Partners"])
        .a("msExchHideFromAddressLists", &["TRUE"])
        .a(
            "legacyExchangeDN",
            &["/o=Contoso/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=ext"],
        );
    e.attrs.push(("objectGUID".into(), guid(n)));
    e
}

#[tokio::test]
async fn ad_mail_contact_becomes_a_synced_mail_contact_and_group_member() {
    let mut entries = people();
    entries.push(ad_contact("Ext", "Ext@Other.org", 40));
    entries.push(ad_contact("Keep", "keep@other.org", 42));
    entries.push(group(
        "sales",
        Some("sales@contoso.com"),
        &[ALICE, EXT_DN],
        10,
    ));
    let e = env(entries).await;
    let alice = e.mailbox("alice@contoso.com").await;
    let local = e
        .store
        .create_contact("mine@other.org", "Mine")
        .await
        .unwrap();
    let s = e.sync().await;
    assert_eq!((s.contacts_seen, s.contacts_added), (2, 2), "{s}");
    let c = e
        .store
        .contacts()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.address == "ext@other.org")
        .unwrap();
    assert_eq!(c.source, Source::Ad);
    assert_eq!(c.display_name, "Ext External");
    assert!(c.hidden && !c.mail_user);
    assert_eq!(c.ad_dn.as_deref(), Some(EXT_DN));
    let attrs: std::collections::BTreeMap<String, String> = e
        .store
        .contact_attrs(c.id)
        .await
        .unwrap()
        .into_iter()
        .map(|a| (a.name, a.value))
        .collect();
    assert_eq!(attrs["alias"], "ext-nick");
    assert_eq!(attrs["department"], "Partners");
    assert!(attrs["x500_addresses"].ends_with("/cn=Recipients/cn=ext"));
    // The group's AD member resolves to the synced contact.
    let sales = e.group("sales").await;
    let m: Vec<Member> = e
        .store
        .group_members(sales.id)
        .await
        .unwrap()
        .into_iter()
        .map(|m| m.member)
        .collect();
    assert!(
        m.contains(&Member::Account(alice)) && m.contains(&Member::Contact(c.id)),
        "{m:?}"
    );
    assert_eq!(s.members_unresolved, 0, "{s}");
    // The x500 address resolves the contact.
    let dir = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::ZERO,
        },
    );
    let snap = dir.snapshot().await.unwrap();
    assert!(
        snap.resolve_legacy_dn(
            "/o=Contoso/ou=Exchange Administrative Group (FYDIBOHF23SPDLT)/cn=Recipients/cn=EXT"
        )
        .is_some()
    );
    // A change in AD follows; the second run changes nothing else.
    e.fake.set(|st| {
        let x = st.entries.iter_mut().find(|x| x.dn == EXT_DN).unwrap();
        x.attrs
            .retain(|(n, _)| n != "displayName" && n != "msExchHideFromAddressLists");
        x.attrs
            .push(("displayName".into(), vec![b"Renamed".to_vec()]));
    });
    let s = e.sync().await;
    assert_eq!((s.contacts_added, s.contacts_updated), (0, 1), "{s}");
    let c = e.store.contact(c.id).await.unwrap();
    assert_eq!((c.display_name.as_str(), c.hidden), ("Renamed", false));
    let s = e.sync().await;
    assert_eq!((s.contacts_updated, s.contacts_removed), (0, 0), "{s}");
    // Gone from AD: only that synchronised contact goes, a local one stays (an empty answer would keep all).
    e.fake.set(|st| st.entries.retain(|x| x.dn != EXT_DN));
    let s = e.sync().await;
    assert_eq!(s.contacts_removed, 1, "{s}");
    assert!(e.store.contact(c.id).await.is_err());
    assert!(e.store.contact(local.id).await.is_ok());
}

#[tokio::test]
async fn ad_contact_never_overwrites_a_local_recipient() {
    let mut entries = people();
    entries.push(ad_contact("Ext", "mine@other.org", 40));
    entries.push(ad_contact("Mbx", "alice@contoso.com", 41));
    let e = env(entries).await;
    e.mailbox("alice@contoso.com").await;
    let local = e
        .store
        .create_contact("mine@other.org", "Mine")
        .await
        .unwrap();
    let s = e.sync().await;
    assert_eq!((s.contacts_added, s.conflicts), (0, 2), "{s}");
    let c = e.store.contact(local.id).await.unwrap();
    assert_eq!((c.source, c.display_name.as_str()), (Source::Local, "Mine"));
}

#[tokio::test]
async fn ad_mail_user_without_a_mailbox_becomes_a_mail_user() {
    let mut entries = people();
    entries.push(
        user("Dave", "dave@contoso.com", 50)
            .a("msExchRecipientTypeDetails", &["128"])
            .a("targetAddress", &["SMTP:dave@partner.example"]),
    );
    entries.push(group(
        "sales",
        Some("sales@contoso.com"),
        &["CN=Dave,OU=People,DC=contoso,DC=com"],
        10,
    ));
    // Every user would get a mailbox: a mail user does not.
    let e = env_with(entries, "create_mailboxes = \"all\"\n").await;
    let s = e.sync().await;
    assert_eq!(s.contacts_added, 1, "{s}");
    assert!(
        e.store
            .account_by_address("dave@contoso.com")
            .await
            .unwrap()
            .is_none()
    );
    let c = e
        .store
        .contacts()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.address == "dave@partner.example")
        .unwrap();
    assert!(c.mail_user && c.source == Source::Ad);
    let sales = e.group("sales").await;
    assert!(
        e.store
            .group_members(sales.id)
            .await
            .unwrap()
            .iter()
            .any(|m| m.member == Member::Contact(c.id))
    );
}

#[tokio::test]
async fn a_disabled_ad_user_loses_its_app_passwords_until_re_enabled() {
    let mut entries = people();
    entries[0] = entries[0].clone().a("userAccountControl", &["514"]);
    entries[1] = entries[1].clone().a("userAccountControl", &["512"]);
    let e = env_with(entries, "create_mailboxes = \"all\"\n").await;
    let s = e.sync().await;
    assert_eq!(s.accounts_created, 3, "{s}");
    let id = |a: &'static str| {
        let st = e.store.clone();
        async move { st.account_by_address(a).await.unwrap().unwrap().id }
    };
    let (alice, bob, carol) = (
        id("alice@contoso.com").await,
        id("bob@contoso.com").await,
        id("carol@contoso.com").await,
    );
    // A mailbox created by this very sync already carries the flag.
    assert!(e.store.account_ad_disabled(alice).await.unwrap());
    assert!(e.store.account_profile(alice).await.unwrap().ad_disabled);
    assert!(!e.store.account_ad_disabled(bob).await.unwrap());
    assert!(
        !e.store.account_ad_disabled(carol).await.unwrap(),
        "no userAccountControl: not disabled"
    );

    let ews = ex_auth::Via::new(ex_store::AppProtocol::Ews, None);
    let secret = ex_auth::app_password::create(&e.store, alice, "phone", &[ex_store::AppProtocol::Ews])
        .await
        .unwrap()
        .secret;
    let login = |pw: &str| {
        let (st, creds) = (
            e.store.clone(),
            ex_auth::Credentials {
                username: "alice@contoso.com".into(),
                password: pw.into(),
            },
        );
        async move {
            ex_auth::authenticate_as(&st, &creds, Some("contoso.com"), ews)
                .await
                .map(|a| a.id)
                .map_err(|e| format!("{e:?}"))
        }
    };
    let wrong = login("xxxxx-xxxxx-xxxxx-xxxxx-xxxxx-xxxxx").await;
    assert!(wrong.is_err());
    assert_eq!(login(&secret).await, wrong, "refused exactly like a wrong secret");
    assert!(
        ex_auth::ntlm_candidates(&e.store, "alice", "CONTOSO", Some("contoso.com"), ews)
            .await
            .is_err(),
        "no NTLM candidates while disabled"
    );

    // An unreadable or missing value changes nothing: a read glitch never re-enables anyone.
    e.fake.set(|st| {
        st.entries[0]
            .attrs
            .retain(|(n, _)| !n.eq_ignore_ascii_case("userAccountControl"))
    });
    let s = e.sync().await;
    assert_eq!(s.accounts_updated, 0, "{s}");
    assert!(e.store.account_ad_disabled(alice).await.unwrap());

    // Re-enabled in AD: the next sync clears the flag and the app password works again.
    e.fake.set(|st| {
        st.entries[0]
            .attrs
            .push(("userAccountControl".into(), vec![b"66048".to_vec()]))
    });
    let s = e.sync().await;
    assert_eq!(s.accounts_updated, 1, "{s}");
    assert!(!e.store.account_ad_disabled(alice).await.unwrap());
    assert_eq!(login(&secret).await, Ok(alice));
    let (_, c) = ex_auth::ntlm_candidates(&e.store, "alice", "CONTOSO", Some("contoso.com"), ews)
        .await
        .unwrap();
    assert!(c.iter().all(|c| c.app_password.is_some()) && !c.is_empty());

    // Disabled again (signed form of the value): refused again, also on the cache-hit path.
    e.fake.set(|st| {
        for (n, v) in &mut st.entries[0].attrs {
            if n == "userAccountControl" {
                *v = vec![b"-2147483134".to_vec()];
            }
        }
    });
    let s = e.sync().await;
    assert_eq!(s.accounts_updated, 1, "{s}");
    assert_eq!(login(&secret).await, wrong);
    assert!(e.store.account(alice).await.is_ok(), "nothing is deleted");
}

// ------------------------------------------------------------------------------ forwarding (altRecipient & co.)

/// The forwarding settings a mailbox has stored: name -> (value, source).
async fn forwarding_of(e: &Env, id: i64) -> Vec<(String, String, Source)> {
    e.store
        .attrs(id)
        .await
        .unwrap()
        .into_iter()
        .filter(|a| {
            [
                "forwarding_address",
                "forwarding_smtp_address",
                "deliver_to_mailbox_and_forward",
            ]
            .contains(&a.name.as_str())
        })
        .map(|a| (a.name, a.value, a.source))
        .collect()
}

async fn cat(dir: &Directory) -> Arc<ex_directory::Snapshot> {
    dir.snapshot().await.unwrap()
}

const SALES_DN: &str = "CN=sales,OU=Groups,DC=contoso,DC=com";

#[tokio::test]
async fn forwarding_follows_ad_to_any_recipient_and_reaches_the_categorizer() {
    let mut entries = people();
    // Alice forwards to Carol, who sorts after her (the target exists only after the user pass), keeps a copy, and has
    // an SMTP forwarding address too; Bob forwards to a mail contact, Carol to a group.
    entries[0] = entries[0]
        .clone()
        .a("altRecipient", &[CAROL])
        .a("msExchGenericForwardingAddress", &["smtp:Ext.Fwd@Fabrikam.com"])
        .a("deliverAndRedirect", &["TRUE"]);
    entries[1] = entries[1].clone().a("altRecipient", &[EXT_DN]);
    entries[2] = entries[2].clone().a("altRecipient", &[SALES_DN]);
    entries.push(ad_contact("Ext", "ext@other.org", 40));
    entries.push(group("sales", Some("sales@contoso.com"), &[BOB], 10));
    let e = env(entries).await;
    let (alice, bob, carol) = (
        e.mailbox("alice@contoso.com").await,
        e.mailbox("bob@contoso.com").await,
        e.mailbox("carol@contoso.com").await,
    );
    let s = e.sync().await;
    assert_eq!(s.forwarding_unresolved, 0, "{s}");
    assert!(s.forwarding.is_empty(), "only a dry run lists forwarding");
    let ext = e.store.contacts().await.unwrap()[0].id;
    let sales = e.group("sales").await.id;
    let ad = |n: &str, v: String| (n.to_owned(), v, Source::Ad);
    assert_eq!(
        forwarding_of(&e, alice).await,
        vec![
            ad("deliver_to_mailbox_and_forward", "true".into()),
            ad("forwarding_address", format!("account:{carol}")),
            ad("forwarding_smtp_address", "Ext.Fwd@Fabrikam.com".into()),
        ]
    );
    assert_eq!(
        forwarding_of(&e, bob).await,
        vec![ad("forwarding_address", format!("contact:{ext}"))]
    );
    assert_eq!(
        forwarding_of(&e, carol).await,
        vec![ad("forwarding_address", format!("group:{sales}"))]
    );
    // What SMTP delivery does with it.
    let dir = Directory::with_options(
        e.store.clone(),
        Options {
            poll_interval: Duration::ZERO,
        },
    );
    let sender = ex_directory::SenderContext {
        account: None,
        authenticated: true,
        ..Default::default()
    };
    let c = cat(&dir).await.categorize(sender, &["alice@contoso.com"]);
    // A copy for alice; carol -> sales -> bob -> the contact. ForwardingAddress wins over ForwardingSmtpAddress.
    assert_eq!(c.delivery.accounts, vec![alice], "{c:?}");
    assert_eq!(c.delivery.external, vec!["ext@other.org".to_owned()], "{c:?}");
    let c = cat(&dir).await.categorize(sender, &["bob@contoso.com"]);
    assert!(c.delivery.accounts.is_empty(), "{c:?}");
    assert_eq!(c.delivery.external, vec!["ext@other.org".to_owned()]);

    // Running again changes nothing.
    let s = e.sync().await;
    assert_eq!((s.attrs_set, s.attrs_cleared), (0, 0), "{s}");

    // A failed read changes nothing.
    e.fake.set(|st| {
        st.entries[0].attrs.retain(|(n, _)| n != "altRecipient");
        st.fail = Some(1);
    });
    assert!(e.auth.sync_directory(&e.store, &e.domains, false).await.is_err());
    assert_eq!(forwarding_of(&e, alice).await.len(), 3);

    // Cleared in AD: cleared here.
    e.fake.set(|st| {
        st.fail = None;
        st.entries[0].attrs.retain(|(n, _)| {
            n != "msExchGenericForwardingAddress" && n != "deliverAndRedirect"
        });
    });
    let s = e.sync().await;
    assert_eq!(s.attrs_cleared, 3, "{s}");
    assert!(forwarding_of(&e, alice).await.is_empty());
    let c = cat(&dir).await.categorize(sender, &["alice@contoso.com"]);
    assert_eq!(c.delivery.accounts, vec![alice]);
}

#[tokio::test]
async fn an_unresolved_forwarding_target_keeps_the_value_and_is_retried() {
    let mut entries = people();
    entries[0] = entries[0].clone().a("altRecipient", &[CAROL]);
    let e = env(entries).await;
    let alice = e.mailbox("alice@contoso.com").await;
    let carol = e.mailbox("carol@contoso.com").await;
    e.sync().await;
    let fwd = |v: String| vec![("forwarding_address".to_owned(), v, Source::Ad)];
    assert_eq!(forwarding_of(&e, alice).await, fwd(format!("account:{carol}")));

    // AD now names a user exmail does not have (yet): what is stored stays.
    const DAVE: &str = "CN=Dave,OU=People,DC=contoso,DC=com";
    e.fake.set(|st| {
        st.entries[0].attrs.retain(|(n, _)| n != "altRecipient");
        st.entries[0]
            .attrs
            .push(("altRecipient".into(), vec![DAVE.as_bytes().to_vec()]));
    });
    let s = e.sync().await;
    assert_eq!(s.forwarding_unresolved, 1, "{s}");
    assert_eq!(forwarding_of(&e, alice).await, fwd(format!("account:{carol}")));

    // The next run, after Dave got his mailbox, resolves it.
    e.fake
        .set(|st| st.entries.push(user("Dave", "dave@contoso.com", 4)));
    let dave = e.mailbox("dave@contoso.com").await;
    let s = e.sync().await;
    assert_eq!(s.forwarding_unresolved, 0, "{s}");
    assert_eq!(forwarding_of(&e, alice).await, fwd(format!("account:{dave}")));
}

#[tokio::test]
async fn forwarding_set_locally_is_not_overwritten() {
    let mut entries = people();
    entries[0] = entries[0]
        .clone()
        .a("altRecipient", &[CAROL])
        .a("msExchGenericForwardingAddress", &["SMTP:ad@fabrikam.com"])
        .a("deliverAndRedirect", &["TRUE"]);
    let e = env(entries).await;
    let alice = e.mailbox("alice@contoso.com").await;
    let bob = e.mailbox("bob@contoso.com").await;
    e.mailbox("carol@contoso.com").await;
    let local = [
        ("forwarding_address", format!("account:{bob}")),
        ("forwarding_smtp_address", "local@fabrikam.com".to_owned()),
        ("deliver_to_mailbox_and_forward", "false".to_owned()),
    ];
    for (n, v) in &local {
        e.store.set_attr(alice, n, v, Source::Local).await.unwrap();
    }
    let s = e.sync().await;
    assert!(s.attrs_pinned >= 3, "{s}");
    let mut want: Vec<_> = local
        .iter()
        .map(|(n, v)| (n.to_string(), v.clone(), Source::Local))
        .collect();
    want.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(forwarding_of(&e, alice).await, want);
}

#[tokio::test]
async fn a_dry_run_lists_the_forwarding_and_writes_nothing() {
    let mut entries = people();
    // Alice (an existing mailbox) forwards to Bob, whose mailbox the run would create; Bob forwards by SMTP; Carol
    // names a recipient exmail does not have; a non-SMTP generic address is no SMTP forwarding.
    entries[0] = entries[0].clone().a("altRecipient", &[BOB]);
    entries[1] = entries[1]
        .clone()
        .a("msExchGenericForwardingAddress", &["fwd@fabrikam.com"])
        .a("deliverAndRedirect", &["TRUE"]);
    entries[2] = entries[2]
        .clone()
        .a("altRecipient", &["CN=Gone,OU=People,DC=contoso,DC=com"])
        .a("msExchGenericForwardingAddress", &["X400:c=US;a= ;p=Contoso;o=Exchange;s=Gone;"]);
    let e = env_with(entries, "create_mailboxes = \"all\"").await;
    let alice = e.mailbox("alice@contoso.com").await;
    e.store
        .set_attr(alice, "forwarding_smtp_address", "kept@fabrikam.com", Source::Local)
        .await
        .unwrap();
    let before = e.store.directory_generation().await.unwrap();
    let s = e
        .auth
        .sync_directory(&e.store, &e.domains, true)
        .await
        .unwrap();
    assert_eq!(e.store.directory_generation().await.unwrap(), before);
    assert_eq!(
        forwarding_of(&e, alice).await,
        vec![(
            "forwarding_smtp_address".to_owned(),
            "kept@fabrikam.com".to_owned(),
            Source::Local
        )]
    );
    assert_eq!(s.forwarding_unresolved, 1, "{s}");
    let by = |m: &str| {
        s.forwarding
            .iter()
            .find(|p| p.mailbox == m)
            .unwrap_or_else(|| panic!("{m} not listed: {s}"))
    };
    let a = by("alice@contoso.com");
    assert_eq!(
        (a.forwarding_address.as_deref(), a.forwarding_address_resolves, a.new_mailbox),
        (Some("bob@contoso.com"), true, false)
    );
    assert_eq!(a.pinned, vec!["ForwardingSmtpAddress"]);
    let b = by("bob@contoso.com");
    assert_eq!(
        (b.forwarding_smtp_address.as_deref(), b.deliver_to_mailbox_and_forward, b.new_mailbox),
        (Some("fwd@fabrikam.com"), true, true)
    );
    let c = by("carol@contoso.com");
    assert!(!c.forwarding_address_resolves && c.forwarding_smtp_address.is_none(), "{c:?}");
    assert_eq!(s.forwarding.len(), 3, "{s}");
    let text = s.to_string();
    assert!(
        text.contains("alice@contoso.com: ForwardingAddress bob@contoso.com [local value kept: ForwardingSmtpAddress]"),
        "{text}"
    );
    assert!(
        text.contains("bob@contoso.com: ForwardingSmtpAddress smtp:fwd@fabrikam.com, DeliverToMailboxAndForward [new mailbox]"),
        "{text}"
    );
}

fn jpeg(tag: u8) -> Vec<u8> {
    vec![0xFF, 0xD8, 0xFF, 0xE0, tag, tag, tag]
}

fn with_photo(mut e: E, photo: Vec<u8>) -> E {
    e.attrs.retain(|(n, _)| n != "thumbnailPhoto");
    e.attrs.push(("thumbnailPhoto".into(), vec![photo]));
    e
}

#[tokio::test]
async fn thumbnail_photo_follows_ad_but_an_uploaded_photo_stays() {
    let mut entries = people();
    entries[0] = with_photo(entries[0].clone(), jpeg(1));
    entries[1] = with_photo(entries[1].clone(), jpeg(2));
    let e = env(entries).await;
    let alice = e.mailbox("alice@contoso.com").await;
    let bob = e.mailbox("bob@contoso.com").await;
    let carol = e.mailbox("carol@contoso.com").await;
    // Bob uploaded a photo himself (Set-UserPhoto / OWA write the 64x64 size as the directory photo).
    e.store.photo_set_ad_thumbnail(bob, Some(&jpeg(9))).await.unwrap();
    // A dry run counts and writes nothing.
    let s = e.auth.sync_directory(&e.store, &e.domains, true).await.unwrap();
    assert_eq!((s.photos_added, s.photos_changed, s.photos_removed, s.photos_pinned), (1, 0, 0, 1), "{s}");
    assert!(e.store.photo_ad_thumbnail(alice).await.unwrap().is_none());
    let s = e.sync().await;
    assert_eq!((s.photos_added, s.photos_pinned), (1, 1), "{s}");
    assert_eq!(e.store.photo_ad_thumbnail(alice).await.unwrap(), Some(jpeg(1)));
    assert_eq!(e.store.photo_ad_thumbnail(bob).await.unwrap(), Some(jpeg(9)), "the uploaded photo is never overwritten");
    assert!(e.store.photo_ad_thumbnail(carol).await.unwrap().is_none());
    // The photo is served after the mailbox's own (`ADPhotoHandler`), at every size, without an ETag.
    let served = e.store.photo_retrieve(alice, ex_store::photo::PhotoSize::Hr96, false, None).await.unwrap();
    assert_eq!(served, ex_store::photo::Served::Directory(jpeg(1)));
    // AD changes it.
    e.fake.set(|st| st.entries[0] = with_photo(st.entries[0].clone(), jpeg(3)));
    let s = e.sync().await;
    assert_eq!(s.photos_changed, 1, "{s}");
    assert_eq!(e.store.photo_ad_thumbnail(alice).await.unwrap(), Some(jpeg(3)));
    // An unusable value (not a picture) changes nothing.
    e.fake.set(|st| st.entries[0] = with_photo(st.entries[0].clone(), b"junk".to_vec()));
    let s = e.sync().await;
    assert_eq!((s.photos_changed, s.photos_removed), (0, 0), "{s}");
    assert_eq!(e.store.photo_ad_thumbnail(alice).await.unwrap(), Some(jpeg(3)));
    // A failed read changes nothing.
    e.fake.set(|st| st.fail = Some(1));
    assert!(e.auth.sync_directory(&e.store, &e.domains, false).await.is_err());
    assert_eq!(e.store.photo_ad_thumbnail(alice).await.unwrap(), Some(jpeg(3)));
    e.fake.set(|st| st.fail = None);
    // AD clears it: the synced photo goes, the uploaded one stays.
    e.fake.set(|st| {
        st.entries[0].attrs.retain(|(n, _)| n != "thumbnailPhoto");
        st.entries[1].attrs.retain(|(n, _)| n != "thumbnailPhoto");
    });
    let s = e.sync().await;
    assert_eq!(s.photos_removed, 1, "{s}");
    assert!(e.store.photo_ad_thumbnail(alice).await.unwrap().is_none());
    assert_eq!(e.store.photo_ad_thumbnail(bob).await.unwrap(), Some(jpeg(9)));
}

/// A synchronised contact keeps all its SMTP proxy addresses (they resolve it and show in `EmailAddresses`), not only the
/// external address; a value set locally stays.
#[tokio::test]
async fn ad_contact_keeps_its_smtp_proxy_addresses() {
    let mut entries = people();
    entries.push(ad_contact("Ext", "ext@other.org", 40).a(
        "proxyAddresses",
        &["SMTP:ext@other.org", "smtp:Ext2@other.org", "smtp:ext3@other.org", "x500:/o=Old/cn=Recipients/cn=ext"],
    ));
    entries.push(ad_contact("Pin", "pin@other.org", 41).a("proxyAddresses", &["SMTP:pin@other.org", "smtp:pin2@other.org"]));
    let e = env(entries).await;
    e.sync().await;
    let contacts = e.store.contacts().await.unwrap();
    let c = contacts.iter().find(|c| c.address == "ext@other.org").unwrap();
    let pin = contacts.iter().find(|c| c.address == "pin@other.org").unwrap();
    let attr = |attrs: Vec<ex_store::Attr>, n: &str| attrs.into_iter().find(|a| a.name == n);
    let a = attr(e.store.contact_attrs(c.id).await.unwrap(), "smtp_aliases").unwrap();
    assert_eq!((a.value.as_str(), a.source), ("ext2@other.org\next3@other.org", Source::Ad));
    // The aliases resolve the contact and are listed after the external address.
    let dir = Directory::with_options(e.store.clone(), Options { poll_interval: Duration::ZERO });
    let snap = dir.snapshot().await.unwrap();
    assert!(matches!(snap.resolve("EXT3@other.org"), Some(ex_directory::Recipient::Contact { id, .. }) if id == c.id));
    let facts = snap.facts(ex_directory::Target::Contact(c.id)).unwrap();
    assert_eq!(facts.addresses, ["ext@other.org", "ext2@other.org", "ext3@other.org"]);
    // Removed in AD: the value goes; pinned locally: it stays.
    e.store.unset_contact_attr(pin.id, "smtp_aliases").await.unwrap();
    e.store.set_contact_attr(pin.id, "smtp_aliases", "mine@other.org").await.unwrap();
    e.fake.set(|st| {
        for x in st.entries.iter_mut().filter(|x| x.dn.starts_with("CN=Ext,") || x.dn.starts_with("CN=Pin,")) {
            x.attrs.retain(|(n, _)| n != "proxyAddresses");
        }
    });
    e.sync().await;
    assert!(attr(e.store.contact_attrs(c.id).await.unwrap(), "smtp_aliases").is_none());
    assert_eq!(attr(e.store.contact_attrs(pin.id).await.unwrap(), "smtp_aliases").unwrap().value, "mine@other.org");
}

// ------------------------------------------------------------------------------ users gone from AD

async fn login(e: &Env, address: &str) -> bool {
    let creds = ex_auth::Credentials { username: address.into(), password: "secret".into() };
    ex_auth::authenticate_with(&e.store, &creds, Some("contoso.com"), None).await.is_ok()
}

/// Local-password mailboxes for the people, synced once, so that they are AD mailboxes.
async fn ad_mailboxes(mut entries: Vec<E>, names: &[&str]) -> (Env, Vec<i64>) {
    for (i, n) in names.iter().enumerate().skip(3) {
        entries.push(user(n, &format!("{}@contoso.com", n.to_lowercase()), 20 + i as u8));
    }
    let e = env(entries).await;
    let hash = ex_auth::hash_password("secret");
    let mut ids = Vec::new();
    for n in names {
        let addr = format!("{}@contoso.com", n.to_lowercase());
        ids.push(e.store.create_account(&addr, n, Some(&hash)).await.unwrap().id);
    }
    let s = e.sync().await;
    assert_eq!((s.accounts_adopted, s.accounts_missing), (names.len(), 0), "{s}");
    (e, ids)
}

async fn marked(e: &Env, id: i64) -> bool {
    e.store.attrs(id).await.unwrap().iter().any(|a| a.name == "ad_missing")
}

fn remove(e: &Env, names: &[&str]) {
    e.fake.set(|st| st.entries.retain(|x| !names.iter().any(|n| x.dn.starts_with(&format!("CN={n},")))));
}

/// The connected mailbox of `address`, if there is one.
async fn connected(e: &Env, address: &str) -> Option<i64> {
    e.store.account_by_address(address).await.unwrap().map(|a| a.id)
}

/// The mailboxes disconnected because their user is gone: `(address, id)`.
async fn missing(e: &Env) -> Vec<(String, i64)> {
    let all = e.store.disconnected_mailboxes().await.unwrap();
    all.into_iter().filter(|m| m.missing).map(|m| (m.address, m.id)).collect()
}

/// Sets the database's `MailboxRetention`; nothing disconnected before is younger than zero.
async fn retention(e: &Env, days: u64) {
    let mut d = e.store.database_defaults().await.unwrap();
    d.mailbox_retention = std::time::Duration::from_secs(days * 24 * 3600);
    e.store.set_database_defaults(&d).await.unwrap();
}

async fn mail(e: &Env, id: i64, text: &str) {
    let inbox = e.store.folder_by_role(id, ex_store::FolderRole::Inbox).await.unwrap().id;
    let mime = format!("Subject: {text}\r\n\r\n{text}\r\n");
    e.store.append_message(id, inbox, mime.as_bytes(), Default::default(), &[], None).await.unwrap();
}

async fn items(e: &Env, id: i64) -> u64 {
    e.store.usage(id).await.unwrap().items
}

#[tokio::test]
async fn a_user_gone_from_ad_is_disconnected_and_connected_again() {
    let (e, ids) = ad_mailboxes(people(), &["Alice", "Bob", "Carol"]).await;
    e.store.add_address(ids[0], "al@contoso.com").await.unwrap();
    e.store.sync_attr(ids[0], "custom_attribute1", Some("kept")).await.unwrap();
    e.store.set_attr(ids[0], "custom_attribute2", "set here", ex_store::Source::Local).await.unwrap();
    mail(&e, ids[0], "hello").await;
    let before = items(&e, ids[0]).await;

    remove(&e, &["Alice"]);
    let s = e.sync().await;
    assert_eq!((s.accounts_missing, s.missing_held), (1, 0), "{s}");
    assert_eq!(connected(&e, "alice@contoso.com").await, None);
    assert_eq!(connected(&e, "al@contoso.com").await, None);
    assert!(!login(&e, "alice@contoso.com").await && login(&e, "bob@contoso.com").await);
    let gone = missing(&e).await;
    assert_eq!(gone.iter().map(|g| g.0.as_str()).collect::<Vec<_>>(), ["alice@contoso.com"]);
    assert_eq!(items(&e, gone[0].1).await, before);
    // Once, and kept while MailboxRetention runs (the store's own purge leaves it to the sync).
    let s = e.sync().await;
    assert_eq!((s.accounts_missing, s.accounts_purged, s.accounts_reconnected), (0, 0, 0), "{s}");
    retention(&e, 0).await;
    assert_eq!(e.store.purge_disconnected(Default::default()).await.unwrap(), 0);
    retention(&e, 30).await;

    // Back within the 30 days, renamed and with another address: the same mailbox, with all it had.
    let mut back = user("Alicia", "alicia@contoso.com", 1);
    back.attrs.retain(|(n, _)| n != "displayName");
    back.attrs.push(("displayName".into(), vec![b"Alicia".to_vec()]));
    e.fake.set(|st| st.entries.push(back));
    let s = e.sync().await;
    assert_eq!((s.accounts_reconnected, s.accounts_created), (1, 0), "{s}");
    let id = connected(&e, "alicia@contoso.com").await.expect("connected again");
    assert_eq!(connected(&e, "al@contoso.com").await, Some(id));
    assert_eq!(e.store.account(id).await.unwrap().display_name, "Alicia");
    assert_eq!(items(&e, id).await, before);
    let attrs = e.store.attrs(id).await.unwrap();
    for v in ["kept", "set here"] {
        assert!(attrs.iter().any(|a| a.value == v), "{attrs:?}");
    }
    assert!(missing(&e).await.is_empty());
    assert!(login(&e, "alicia@contoso.com").await, "the password set here comes back");
}

#[tokio::test]
async fn after_the_retention_time_the_mailbox_is_destroyed_and_the_user_gets_a_new_one() {
    let e = env_with(people(), "create_mailboxes = \"all\"").await;
    e.sync().await;
    let alice = connected(&e, "alice@contoso.com").await.unwrap();
    mail(&e, alice, "old").await;
    let old = items(&e, alice).await;
    remove(&e, &["Alice"]);
    e.sync().await;
    let gone = missing(&e).await[0].1;
    retention(&e, 0).await;
    // A directory that cannot be asked destroys nothing, however old.
    e.fake.set(|st| st.fail_lookup = Some(50));
    let s = e.sync().await;
    assert_eq!(s.accounts_purged, 0, "{s}");
    e.fake.set(|st| st.fail_lookup = None);
    let s = e.auth.sync_directory(&e.store, &e.domains, true).await.unwrap();
    assert_eq!(s.accounts_purged, 1, "{s}");
    assert_eq!(missing(&e).await.len(), 1);
    let s = e.sync().await;
    assert_eq!(s.accounts_purged, 1, "{s}");
    assert!(missing(&e).await.is_empty());
    assert!(e.store.account(gone).await.is_err());
    e.fake.set(|st| st.entries.push(user("Alice", "alice@contoso.com", 1)));
    let s = e.sync().await;
    assert_eq!((s.accounts_reconnected, s.accounts_created), (0, 1), "{s}");
    assert!(items(&e, connected(&e, "alice@contoso.com").await.unwrap()).await < old);
}

#[tokio::test]
async fn a_user_made_again_does_not_get_the_old_mailbox() {
    // With a new mailbox made for it.
    let e = env_with(people(), "create_mailboxes = \"all\"").await;
    e.sync().await;
    let alice = connected(&e, "alice@contoso.com").await.unwrap();
    mail(&e, alice, "old").await;
    remove(&e, &["Alice"]);
    e.sync().await;
    let gone = missing(&e).await[0].1;
    let old = items(&e, gone).await;
    e.fake.set(|st| st.entries.push(user("Alice", "alice@contoso.com", 9)));
    let s = e.sync().await;
    assert_eq!((s.accounts_reconnected, s.accounts_created), (0, 1), "{s}");
    let new = connected(&e, "alice@contoso.com").await.unwrap();
    assert!(new != gone && items(&e, new).await < old);
    assert_eq!((missing(&e).await.len(), items(&e, gone).await), (1, old));

    // Made again before the sync saw the deletion: the old mailbox is disconnected first, not handed over.
    remove(&e, &["Bob"]);
    e.fake.set(|st| st.entries.push(user("Bob", "bob@contoso.com", 10)));
    let bob = connected(&e, "bob@contoso.com").await.unwrap();
    let s = e.sync().await;
    assert_eq!((s.accounts_missing, s.accounts_created, s.accounts_adopted), (1, 1, 0), "{s}");
    assert_ne!(connected(&e, "bob@contoso.com").await.unwrap(), bob);
}

#[tokio::test]
async fn the_address_taken_meanwhile_keeps_the_returning_user_waiting() {
    let (e, _) = ad_mailboxes(people(), &["Alice", "Bob", "Carol"]).await;
    remove(&e, &["Alice"]);
    e.sync().await;
    let other = e.mailbox("alice@contoso.com").await;
    e.fake.set(|st| st.entries.push(user("Alice", "alice@contoso.com", 1)));
    let s = e.sync().await;
    assert_eq!((s.accounts_reconnected, s.accounts_adopted), (0, 0), "{s}");
    assert!(s.conflicts >= 1, "{s}");
    assert_eq!(connected(&e, "alice@contoso.com").await, Some(other));
    let gone = missing(&e).await;
    assert_eq!(gone.len(), 1);
    // The user is there, so nothing is destroyed; the address freed, the mailbox comes back.
    retention(&e, 0).await;
    assert_eq!(e.sync().await.accounts_purged, 0);
    e.store.disconnect_mailbox(other, ex_store::Disconnect::Remove).await.unwrap();
    let s = e.sync().await;
    assert_eq!(s.accounts_reconnected, 1, "{s}");
    assert_eq!(connected(&e, "alice@contoso.com").await, Some(gone[0].1));
}

/// How often one of Alice and Bob has rights on the other's mailbox.
async fn grants(e: &Env) -> usize {
    let mut n = 0;
    for (mailbox, user) in [("bob", "alice"), ("alice", "bob")] {
        let (Some(m), Some(u)) = (connected(e, &format!("{mailbox}@contoso.com")).await, connected(e, &format!("{user}@contoso.com")).await) else { continue };
        let all = e.store.mailbox_grants(m).await.unwrap();
        n += all.iter().filter(|p| p.trustee == ex_store::Trustee::Account(u)).count();
    }
    n
}

#[tokio::test]
async fn the_archive_goes_comes_back_and_is_purged_with_its_mailbox() {
    let (e, ids) = ad_mailboxes(people(), &["Alice", "Bob", "Carol"]).await;
    let guid = e.store.enable_archive(ids[0], None, "In-Place Archive - Alice").await.unwrap().guid;
    remove(&e, &["Alice"]);
    let s = e.sync().await;
    assert!(e.store.archive_by_guid(guid).await.unwrap().is_none(), "{s}");
    e.fake.set(|st| st.entries.push(user("Alice", "alice@contoso.com", 1)));
    e.sync().await;
    let id = connected(&e, "alice@contoso.com").await.unwrap();
    assert_eq!(e.store.archive_of(id).await.unwrap().map(|a| a.guid), Some(guid));
    remove(&e, &["Alice"]);
    e.sync().await;
    assert_eq!(e.store.disconnected_mailboxes().await.unwrap().len(), 2);
    retention(&e, 0).await;
    assert_eq!(e.sync().await.accounts_purged, 1);
    assert!(e.store.disconnected_mailboxes().await.unwrap().is_empty());
}

/// Alice as the catalog has her: in another domain of the forest.
fn alice_moved() -> E {
    let mut a = user("Alice", "alice@contoso.com", 1);
    a.dn = "CN=Alice,OU=People,DC=emea,DC=other,DC=com".into();
    a
}

/// Three adopted mailboxes in a forest of `domains` domains whose catalog is `gc`.
async fn in_forest(domains: usize, gc: u16) -> (Env, Vec<i64>) {
    let e = env_forest(people(), "", domains, gc).await;
    let mut ids = Vec::new();
    for n in ["alice", "bob", "carol"] {
        ids.push(e.mailbox(&format!("{n}@contoso.com")).await);
    }
    assert_eq!(e.sync().await.accounts_adopted, 3);
    (e, ids)
}

#[tokio::test]
async fn a_user_moved_to_another_domain_is_found_in_the_global_catalog() {
    let gc = Fake::start(people()).await;
    let (e, ids) = in_forest(2, gc.port).await;
    gc.set(|st| st.entries[0] = alice_moved());
    remove(&e, &["Alice"]);
    let s = e.sync().await;
    assert_eq!((s.accounts_missing, s.missing_held), (0, 0), "{s}");
    assert!(s.missing_undecided.is_none() && e.store.account(ids[0]).await.is_ok(), "{s}");

    // Deleted: the catalog does not have her either.
    gc.set(|st| st.entries.retain(|x| !x.dn.starts_with("CN=Alice,")));
    let s = e.sync().await;
    assert_eq!(s.accounts_missing, 1, "{s}");
    assert_eq!(missing(&e).await.len(), 1);

    // Back, in the other domain.
    gc.set(|st| st.entries.push(alice_moved()));
    let s = e.sync().await;
    assert_eq!((s.accounts_reconnected, s.accounts_purged), (1, 0), "{s}");
    assert!(e.store.account_by_address("alice@contoso.com").await.unwrap().is_some());
}

#[tokio::test]
async fn without_the_catalog_one_domain_is_decided_and_more_are_not() {
    let (e, _) = in_forest(1, closed_port()).await;
    remove(&e, &["Alice"]);
    let s = e.sync().await;
    assert_eq!(s.accounts_missing, 1, "{s}");
    assert!(s.missing_undecided.is_none(), "{s}");

    let (e, ids) = in_forest(2, closed_port()).await;
    remove(&e, &["Alice"]);
    let s = e.sync().await;
    assert_eq!((s.accounts_missing, s.missing_held), (0, 0), "{s}");
    let (n, why) = s.missing_undecided.clone().unwrap();
    assert!(n == 1 && why.contains("2 domains"), "{why}");
    assert!(s.to_string().contains("not decided:"), "{s}");
    assert!(e.store.account(ids[0]).await.is_ok() && !marked(&e, ids[0]).await);
}

#[tokio::test]
async fn an_undecided_lookup_purges_nothing() {
    let gc = Fake::start(people()).await;
    let (e, _) = in_forest(2, gc.port).await;
    gc.set(|st| st.entries.retain(|x| !x.dn.starts_with("CN=Alice,")));
    remove(&e, &["Alice"]);
    assert_eq!(e.sync().await.accounts_missing, 1);
    retention(&e, 0).await;
    gc.set(|st| st.fail = Some(52));
    let s = e.sync().await;
    assert_eq!(s.accounts_purged, 0, "{s}");
    assert_eq!(missing(&e).await.len(), 1);
    gc.set(|st| st.fail = None);
    assert_eq!(e.sync().await.accounts_purged, 1);
}

#[tokio::test]
async fn unreadable_partitions_without_the_catalog_decide_nothing() {
    let (e, ids) = in_forest(1, closed_port()).await;
    // No RootDSE answer; then no domain listed.
    for drop_root in [true, false] {
        e.fake.set(|st| {
            st.entries.retain(|x| if drop_root { !x.dn.is_empty() } else { !x.dn.contains("CN=Partitions") });
            st.entries.retain(|x| !x.dn.starts_with("CN=Alice,"));
            if !drop_root {
                st.entries.push(forest(0).remove(0));
            }
        });
        let s = e.sync().await;
        assert_eq!(s.accounts_missing, 0, "{s}");
        assert!(s.missing_undecided.is_some(), "{s}");
        assert!(e.store.account(ids[0]).await.is_ok());
    }
}

#[tokio::test]
async fn permissions_and_group_memberships_come_back() {
    let (e, ids) = ad_mailboxes(people(), &["Alice", "Bob", "Carol"]).await;
    for (mailbox, user) in [(ids[1], ids[0]), (ids[0], ids[1])] {
        e.store.grant_mailbox_rights(mailbox, ex_store::Trustee::Account(user), 1, None).await.unwrap();
    }
    assert_eq!(grants(&e).await, 2);
    // Both go, one after the other, and come back.
    remove(&e, &["Alice"]);
    e.sync().await;
    remove(&e, &["Bob"]);
    e.sync().await;
    assert_eq!((missing(&e).await.len(), grants(&e).await), (2, 0));
    e.fake.set(|st| st.entries.push(user("Alice", "alice@contoso.com", 1)));
    e.sync().await;
    e.fake.set(|st| st.entries.push(user("Bob", "bob@contoso.com", 2)));
    e.sync().await;
    assert_eq!(grants(&e).await, 2);
}

#[tokio::test]
async fn disabled_moved_renamed_and_filtered_out_users_are_not_gone() {
    let changes: [fn(&mut E); 4] = [
        |a| a.attrs.push(("userAccountControl".into(), vec![b"514".to_vec()])),
        |a| a.dn = dn_of("Alice", "Former"),
        |a| {
            a.dn = dn_of("Alicia", "People");
            a.attrs.retain(|(n, _)| n != "mail");
            a.attrs.push(("mail".into(), vec![b"alicia@contoso.com".to_vec()]));
        },
        // No longer what the user filter asks for, as one taken out of the configured group.
        |a| a.attrs.retain(|(n, _)| n != "mail"),
    ];
    for (n, change) in changes.into_iter().enumerate() {
        let (e, ids) = ad_mailboxes(people(), &["Alice", "Bob", "Carol"]).await;
        e.fake.set(|st| change(&mut st.entries[0]));
        // As if an earlier version had marked her.
        e.store.sync_attr(ids[0], "ad_missing", Some("1")).await.unwrap();
        let s = e.sync().await;
        assert_eq!((s.accounts_missing, s.missing_held), (0, 0), "case {n}: {s}");
        assert!(e.store.account(ids[0]).await.is_ok(), "case {n}");
        assert!(missing(&e).await.is_empty() && !marked(&e, ids[0]).await, "case {n}");
    }
}

#[tokio::test]
async fn a_user_marked_by_the_previous_version_is_disconnected_from_now() {
    let (e, ids) = ad_mailboxes(people(), &["Alice", "Bob", "Carol"]).await;
    e.store.sync_attr(ids[0], "ad_missing", Some("1")).await.unwrap();
    remove(&e, &["Alice"]);
    let began = chrono::Utc::now();
    let s = e.sync().await;
    assert_eq!(s.accounts_missing, 1, "{s}");
    let m = e.store.disconnected_mailboxes().await.unwrap().remove(0);
    assert!(m.missing && m.disconnected_at.timestamp() >= began.timestamp(), "the 30 days start now");
    e.fake.set(|st| st.entries.push(user("Alice", "alice@contoso.com", 1)));
    e.sync().await;
    assert!(!marked(&e, m.id).await && login(&e, "alice@contoso.com").await);
}

#[tokio::test]
async fn an_administrator_disabled_or_removed_mailbox_is_not_reconnected() {
    for how in [ex_store::Disconnect::Disable, ex_store::Disconnect::Remove] {
        let (e, ids) = ad_mailboxes(people(), &["Alice", "Bob", "Carol"]).await;
        let gone = e.store.disconnect_mailbox(ids[0], how).await.unwrap();
        remove(&e, &["Alice"]);
        e.sync().await;
        e.fake.set(|st| st.entries.push(user("Alice", "alice@contoso.com", 1)));
        let s = e.sync().await;
        assert_eq!((s.accounts_reconnected, s.accounts_created), (0, 0), "{s}");
        assert!(e.store.disconnected_mailboxes().await.unwrap().iter().any(|m| m.id == gone && !m.missing));
    }
}

#[tokio::test]
async fn local_mailboxes_are_left_alone_and_a_held_mailbox_is_treated_alike() {
    let (e, ids) = ad_mailboxes(people(), &["Alice", "Bob", "Carol"]).await;
    let local = e.mailbox("local@contoso.com").await;
    e.store.set_attr(ids[0], "retention.litigation_hold", "true", ex_store::Source::Local).await.unwrap();
    remove(&e, &["Alice"]);
    let s = e.sync().await;
    assert_eq!(s.accounts_missing, 1, "{s}");
    assert_eq!(connected(&e, "local@contoso.com").await, Some(local));
    retention(&e, 0).await;
    assert_eq!(e.sync().await.accounts_purged, 1);
}

#[tokio::test]
async fn a_failed_or_empty_search_disconnects_nobody() {
    let (e, _) = ad_mailboxes(people(), &["Alice", "Bob", "Carol"]).await;
    // An error, a truncated answer (sizeLimitExceeded), a referral and an expired time limit, for the users and for
    // the lookup of one not returned.
    for rc in [1, 3, 4, 10] {
        e.fake.set(|st| st.fail = Some(rc));
        assert!(e.auth.sync_directory(&e.store, &e.domains, false).await.is_err(), "{rc}");
    }
    e.fake.set(|st| st.fail = None);
    remove(&e, &["Alice"]);
    for rc in [1, 3, 4, 10] {
        e.fake.set(|st| st.fail_lookup = Some(rc));
        let s = e.sync().await;
        assert_eq!((s.accounts_missing, s.missing_held), (0, 0), "{rc}: {s}");
    }
    // An answer without a single user.
    e.fake.set(|st| {
        st.fail_lookup = None;
        no_objects(st);
    });
    let s = e.sync().await;
    assert_eq!((s.accounts_missing, s.missing_held), (0, 3), "{s}");
    for n in ["alice", "bob", "carol"] {
        assert!(login(&e, &format!("{n}@contoso.com")).await);
    }
}

#[tokio::test]
async fn most_users_vanishing_at_once_disconnects_none() {
    let names = ["Alice", "Bob", "Carol", "Dan", "Eve", "Frank", "Grace"];
    let (e, _) = ad_mailboxes(people(), &names).await;
    // Four of seven, as when the right to read an OU is lost.
    remove(&e, &["Alice", "Bob", "Carol", "Dan"]);
    let s = e.auth.sync_directory(&e.store, &e.domains, true).await.unwrap();
    assert_eq!((s.accounts_missing, s.missing_held), (0, 4), "{s}");
    let s = e.sync().await;
    assert_eq!((s.accounts_missing, s.missing_held), (0, 4), "{s}");
    assert!(login(&e, "alice@contoso.com").await);
    // Three of seven are taken for what they look like.
    e.fake.set(|st| st.entries.push(user("Dan", "dan@contoso.com", 23)));
    let s = e.auth.sync_directory(&e.store, &e.domains, true).await.unwrap();
    assert_eq!(s.missing, ["alice@contoso.com", "bob@contoso.com", "carol@contoso.com"], "{s}");
    assert!(missing(&e).await.is_empty(), "a dry run disconnects nothing");
    let s = e.sync().await;
    assert_eq!((s.accounts_missing, s.missing_held), (3, 0), "{s}");
    assert_eq!(missing(&e).await.len(), 3);
}

/// Disable-Mailbox / Remove-Mailbox of an AD mailbox: the sync makes no new one for the user (analysis/124).
#[tokio::test]
async fn a_disabled_mailbox_is_not_made_again() {
    for how in [ex_store::Disconnect::Disable, ex_store::Disconnect::Remove] {
        let e = env_with(people(), "create_mailboxes = \"all\"").await;
        e.sync().await;
        let alice = e.store.account_by_address("alice@contoso.com").await.unwrap().unwrap().id;
        let gone = e.store.disconnect_mailbox(alice, how).await.unwrap();
        let s = e.sync().await;
        assert_eq!((s.accounts_created, s.accounts_adopted), (0, 0), "{s}");
        assert!(e.store.account_by_address("alice@contoso.com").await.unwrap().is_none());
        // A local mailbox that takes the address is not handed to the AD user.
        let other = e.mailbox("alice@contoso.com").await;
        e.sync().await;
        assert_eq!(e.store.account_profile(other).await.unwrap().source, Source::Local);
        // Connected to that AD user again, it follows AD as before.
        e.store.disconnect_mailbox(other, how).await.unwrap();
        let guid = e.store.ad_without_mailbox().await.unwrap().into_iter().next().unwrap();
        e.store.reconnect_mailbox(gone, "alice@contoso.com", "Alice", None).await.unwrap();
        e.store.set_account_source(gone, Source::Ad, Some(&guid), Some(ALICE)).await.unwrap();
        assert!(e.store.ad_without_mailbox().await.unwrap().is_empty());
        let s = e.sync().await;
        assert_eq!(s.accounts_created, 0, "{s}");
        assert_eq!(e.store.account_profile(gone).await.unwrap().source, Source::Ad);
    }
}
