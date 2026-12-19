use super::*;
use axum::http::HeaderValue;

fn proxy(trusted: &[&str], pp: &[&str]) -> Proxy {
    let t: Vec<String> = trusted.iter().map(|s| format!("{s:?}")).collect();
    let p: Vec<String> = pp.iter().map(|s| format!("{s:?}")).collect();
    let c = ex_core::Config::from_toml(&format!("hostname = \"h\"\n[proxy]\ntrusted = [{}]\nproxy_protocol = [{}]", t.join(","), p.join(","))).unwrap();
    c.proxy
}

fn sa(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

fn v2(cmd: u8, fam: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = V2_SIG.to_vec();
    v.push(0x20 | cmd);
    v.push(fam);
    v.extend((payload.len() as u16).to_be_bytes());
    v.extend(payload);
    v
}

fn v2_ipv4(src: [u8; 4], dst: [u8; 4], sp: u16, dp: u16) -> Vec<u8> {
    let mut p = src.to_vec();
    p.extend(dst);
    p.extend(sp.to_be_bytes());
    p.extend(dp.to_be_bytes());
    v2(1, 0x11, &p)
}

async fn read(bytes: &[u8]) -> Result<Header, ProxyError> {
    let mut r = bytes;
    read_header(&mut r).await
}

#[test]
fn v1_parsing() {
    let ok = |l: &str| parse_v1(l.as_bytes());
    assert_eq!(ok("PROXY TCP4 203.0.113.7 10.0.0.1 51234 25\r\n"), Ok(Header::Proxied { src: sa("203.0.113.7:51234"), dst: sa("10.0.0.1:25") }));
    assert_eq!(ok("PROXY TCP6 2001:db8::7 2001:db8::1 51234 993\r\n"), Ok(Header::Proxied { src: sa("[2001:db8::7]:51234"), dst: sa("[2001:db8::1]:993") }));
    assert_eq!(ok("PROXY UNKNOWN\r\n"), Ok(Header::NoAddress));
    assert_eq!(ok("PROXY UNKNOWN ffff::1 ::2 1 2\r\n"), Ok(Header::NoAddress));
    for bad in [
        "PROXY TCP4 203.0.113.7 10.0.0.1 51234\r\n",          // missing field
        "PROXY TCP4 203.0.113.7 10.0.0.1 51234 25 1\r\n",     // extra field
        "PROXY TCP4 2001:db8::7 10.0.0.1 51234 25\r\n",       // family mismatch
        "PROXY TCP6 203.0.113.7 2001:db8::1 51234 25\r\n",
        "PROXY TCP4 203.0.113.256 10.0.0.1 1 2\r\n",          // bad octet
        "PROXY TCP4 203.0.113.7 10.0.0.1 70000 25\r\n",       // port out of range
        "PROXY TCP4 203.0.113.7 10.0.0.1 -1 25\r\n",
        "PROXY TCP4 203.0.113.7 10.0.0.1 051 25\r\n",         // leading zero
        "PROXY TCP4  203.0.113.7 10.0.0.1 1 2\r\n",           // double space
        "PROXY UDP4 203.0.113.7 10.0.0.1 1 2\r\n",
        "PROXY TCP4 203.0.113.7 10.0.0.1 1 2\n",              // LF only
        "PROXY\r\n",
    ] {
        assert!(matches!(ok(bad), Err(ProxyError::Malformed(_))), "{bad:?} -> {:?}", ok(bad));
    }
    assert_eq!(parse_v1(&[b'x'; 108]), Err(ProxyError::TooLarge));
}

#[test]
fn v2_parsing() {
    let h = v2_ipv4([203, 0, 113, 7], [10, 0, 0, 1], 51234, 587);
    let fixed: [u8; 16] = h[..16].try_into().unwrap();
    assert_eq!(parse_v2(&fixed, &h[16..]), Ok(Header::Proxied { src: sa("203.0.113.7:51234"), dst: sa("10.0.0.1:587") }));

    let mut p = Ipv6Addr::LOCALHOST.octets().to_vec();
    p.extend(Ipv6Addr::UNSPECIFIED.octets());
    p.extend(1000u16.to_be_bytes());
    p.extend(25u16.to_be_bytes());
    let h = v2(1, 0x21, &p);
    assert_eq!(parse_v2(h[..16].try_into().unwrap(), &h[16..]), Ok(Header::Proxied { src: sa("[::1]:1000"), dst: sa("[::]:25") }));

    // TLVs after the addresses are skipped.
    let mut h = v2_ipv4([1, 2, 3, 4], [5, 6, 7, 8], 9, 10);
    h.extend([0x04, 0x00, 0x02, 0xAA, 0xBB]);
    let n = (h.len() - 16) as u16;
    h[14..16].copy_from_slice(&n.to_be_bytes());
    assert_eq!(parse_v2(h[..16].try_into().unwrap(), &h[16..]), Ok(Header::Proxied { src: sa("1.2.3.4:9"), dst: sa("5.6.7.8:10") }));

    // LOCAL (health check), UNSPEC and unix families carry no client.
    for h in [v2(0, 0x00, &[]), v2(0, 0x11, &[0; 12]), v2(1, 0x00, &[]), v2(1, 0x31, &[0; 216])] {
        assert_eq!(parse_v2(h[..16].try_into().unwrap(), &h[16..]), Ok(Header::NoAddress));
    }
    // Malformed.
    let short = v2(1, 0x11, &[0; 11]);
    assert!(parse_v2(short[..16].try_into().unwrap(), &short[16..]).is_err());
    let short6 = v2(1, 0x21, &[0; 35]);
    assert!(parse_v2(short6[..16].try_into().unwrap(), &short6[16..]).is_err());
    let mut ver = v2(1, 0x11, &[0; 12]);
    ver[12] = 0x11;
    assert!(parse_v2(ver[..16].try_into().unwrap(), &ver[16..]).is_err());
    assert!(parse_v2(v2(2, 0x11, &[0; 12])[..16].try_into().unwrap(), &[0; 12]).is_err(), "unknown command");
    assert!(parse_v2(v2(1, 0x41, &[0; 12])[..16].try_into().unwrap(), &[0; 12]).is_err(), "unknown family");
}

#[tokio::test]
async fn reading_headers_from_a_stream() {
    // The reader stops exactly after the header, so protocol bytes behind it stay unread.
    let mut data = b"PROXY TCP4 203.0.113.7 10.0.0.1 51234 25\r\nEHLO x\r\n".as_slice();
    assert!(matches!(read_header(&mut data).await, Ok(Header::Proxied { .. })));
    assert_eq!(data, b"EHLO x\r\n");

    let mut bytes = v2_ipv4([9, 9, 9, 9], [10, 0, 0, 1], 1, 2);
    bytes.extend(b"\x16\x03\x01");
    let mut data = bytes.as_slice();
    assert_eq!(read_header(&mut data).await, Ok(Header::Proxied { src: sa("9.9.9.9:1"), dst: sa("10.0.0.1:2") }));
    assert_eq!(data, b"\x16\x03\x01");

    // Not a header at all (a TLS ClientHello, an SMTP command), truncated, and oversized ones.
    assert_eq!(read(b"\x16\x03\x01\x02\x00\x01\x00\x01\xfc\x03\x03\x00").await, Err(ProxyError::NotProxy));
    assert_eq!(read(b"EHLO example.com\r\n").await, Err(ProxyError::NotProxy));
    assert_eq!(read(b"PROXY TCP4 1.2").await, Err(ProxyError::Io));
    assert_eq!(read(b"").await, Err(ProxyError::Io));
    let mut long = b"PROXY TCP4 ".to_vec();
    long.extend([b'1'; 200]);
    long.extend(b"\r\n");
    assert_eq!(read(&long).await, Err(ProxyError::TooLarge));
    let mut big = V2_SIG.to_vec();
    big.extend([0x21, 0x11, 0xff, 0xff]);
    big.extend(vec![0u8; 65535]);
    assert_eq!(read(&big).await, Err(ProxyError::TooLarge), "no 64 KiB allocation from a client-supplied length");
    let mut cut = v2_ipv4([1, 1, 1, 1], [2, 2, 2, 2], 1, 2);
    cut.truncate(20);
    assert_eq!(read(&cut).await, Err(ProxyError::Io));
}

#[tokio::test]
async fn client_addr_trust_rules() {
    let p = proxy(&["10.0.0.5", "10.0.1.0/24"], &["smtp"]);
    let hdr = b"PROXY TCP4 203.0.113.7 10.0.0.1 51234 25\r\n".as_slice();
    // Not a PROXY listener: the peer is the client, nothing is read.
    let mut io = hdr;
    assert_eq!(client_addr(&p, &mut io, sa("198.51.100.1:1"), "imap").await, Some(sa("198.51.100.1:1")));
    assert_eq!(io, hdr);
    // PROXY listener, trusted peer: the header's source.
    let mut io = hdr;
    assert_eq!(client_addr(&p, &mut io, sa("10.0.1.9:4000"), "smtp").await, Some(sa("203.0.113.7:51234")));
    // Untrusted peer: closed, even with a perfect header.
    let mut io = hdr;
    assert_eq!(client_addr(&p, &mut io, sa("198.51.100.1:1"), "smtp").await, None);
    // Trusted peer without a header or with garbage: closed.
    let mut io = b"EHLO x\r\n".as_slice();
    assert_eq!(client_addr(&p, &mut io, sa("10.0.0.5:1"), "smtp").await, None);
    // Health check (v2 LOCAL / v1 UNKNOWN): served with the proxy's address.
    let local = v2(0, 0, &[]);
    let mut io = local.as_slice();
    assert_eq!(client_addr(&p, &mut io, sa("10.0.0.5:1"), "smtp").await, Some(sa("10.0.0.5:1")));
    let mut io = b"PROXY UNKNOWN\r\n".as_slice();
    assert_eq!(client_addr(&p, &mut io, sa("10.0.0.5:1"), "smtp").await, Some(sa("10.0.0.5:1")));
}

#[tokio::test(start_paused = true)]
async fn silent_trusted_peer_times_out() {
    let p = proxy(&["10.0.0.5"], &["imaps"]);
    let (mut a, _keep_open) = tokio::io::duplex(64);
    assert_eq!(client_addr(&p, &mut a, sa("10.0.0.5:1"), "imaps").await, None);
}

fn headers(h: &[(&str, &str)]) -> HeaderMap {
    let mut m = HeaderMap::new();
    for (k, v) in h {
        m.append(axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(), HeaderValue::from_str(v).unwrap());
    }
    m
}

#[test]
fn x_forwarded_for_selection() {
    let p = proxy(&["10.0.0.5", "10.0.1.0/24"], &[]);
    let peer = ip("10.0.0.5");
    let f = |h: &[(&str, &str)]| forwarded_for(&headers(h), &p, peer);
    assert_eq!(f(&[("x-forwarded-for", "203.0.113.7")]), ip("203.0.113.7"));
    // A client-supplied fake entry to the left is never reached: the rightmost untrusted one wins.
    assert_eq!(f(&[("x-forwarded-for", "1.1.1.1, 203.0.113.7")]), ip("203.0.113.7"));
    assert_eq!(f(&[("x-forwarded-for", "1.1.1.1, 203.0.113.7, 10.0.1.20")]), ip("203.0.113.7"), "trusted hops are skipped");
    // Several header lines are one list.
    assert_eq!(f(&[("x-forwarded-for", "1.1.1.1"), ("x-forwarded-for", "203.0.113.7, 10.0.1.2")]), ip("203.0.113.7"));
    assert_eq!(f(&[("x-forwarded-for", "[2001:db8::7]:5000")]), ip("2001:db8::7"));
    assert_eq!(f(&[("x-forwarded-for", "2001:db8::7")]), ip("2001:db8::7"));
    // No header, all-trusted chain, junk: nearest address we can vouch for.
    assert_eq!(f(&[]), peer);
    assert_eq!(f(&[("x-forwarded-for", "10.0.1.7, 10.0.1.8")]), ip("10.0.1.7"));
    assert_eq!(f(&[("x-forwarded-for", "9.9.9.9, unknown")]), peer, "unparseable rightmost entry stops the walk");
    assert_eq!(f(&[("x-forwarded-for", "9.9.9.9, bogus, 10.0.1.8")]), ip("10.0.1.8"));
    assert_eq!(f(&[("x-forwarded-for", "")]), peer);
}

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap()
}

#[test]
fn client_resolution_only_trusts_trusted_peers() {
    let p = proxy(&["10.0.0.5"], &[]);
    let h = headers(&[("x-forwarded-for", "203.0.113.7"), ("x-forwarded-proto", "https")]);
    let trusted = ConnInfo { peer: sa("10.0.0.5:4000"), tls: false };
    let c = resolve_client(&trusted, &h, &p);
    assert_eq!((c.ip, c.https, c.via_proxy), (ip("203.0.113.7"), true, true));
    // IPv4-mapped peer address on a dual-stack socket is still the trusted proxy.
    let mapped = ConnInfo { peer: sa("[::ffff:10.0.0.5]:4000"), tls: false };
    assert_eq!(resolve_client(&mapped, &h, &p).ip, ip("203.0.113.7"));
    // Anyone else: headers are ignored.
    let other = ConnInfo { peer: sa("198.51.100.1:4000"), tls: false };
    let c = resolve_client(&other, &h, &p);
    assert_eq!((c.ip, c.https, c.via_proxy), (ip("198.51.100.1"), false, false));
    let direct_tls = ConnInfo { peer: sa("198.51.100.1:4000"), tls: true };
    assert!(resolve_client(&direct_tls, &headers(&[("x-forwarded-proto", "http")]), &p).https);
    // Trusted peer, no/odd proto header: falls back to the connection's own scheme.
    assert!(!resolve_client(&trusted, &headers(&[("x-forwarded-proto", "gopher")]), &p).https);
    assert_eq!(forwarded_https(&headers(&[("x-forwarded-proto", "http, https")])), Some(true));
    assert_eq!(forwarded_https(&headers(&[("x-forwarded-proto", "HTTPS")])), Some(true));
}

#[test]
fn plain_http_only_for_loopback_and_trusted() {
    let p = proxy(&["10.0.0.5", "10.0.1.0/24"], &[]);
    assert!(plain_http_allowed(ip("127.0.0.1"), &p));
    assert!(plain_http_allowed(ip("::1"), &p));
    assert!(plain_http_allowed(ip("::ffff:127.0.0.1"), &p));
    assert!(plain_http_allowed(ip("10.0.1.77"), &p));
    assert!(!plain_http_allowed(ip("10.0.2.77"), &p));
    assert!(!plain_http_allowed(ip("203.0.113.7"), &p));
    assert!(!plain_http_allowed(ip("2001:db8::1"), &p));
    assert_eq!(plain_http_forbidden().status(), StatusCode::FORBIDDEN);
}

#[test]
fn health_paths() {
    for ok in [
        "/healthcheck", "/HealthCheck", "/healthcheck/", "/owa/healthcheck.htm", "/EWS/HealthCheck.htm", "/Microsoft-Server-ActiveSync/healthcheck.htm",
        "/mapi/healthcheck.htm", "/Autodiscover/healthcheck.htm", "/OAB/healthcheck.htm",
    ] {
        assert!(is_healthcheck_path(ok), "{ok}");
    }
    for no in ["/", "/health", "/healthcheck.htm", "/rpc/healthcheck.htm", "/owa/healthcheck", "/ews/exchange.asmx", "/owa/x/healthcheck.htm", "/healthcheckx"] {
        assert!(!is_healthcheck_path(no), "{no}");
    }
}

#[tokio::test]
async fn health_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let config = ex_core::Config::from_toml(&format!("hostname = \"mail.example.test\"\ndata_dir = {:?}", dir.path())).unwrap();
    let store = ex_store::Store::open(dir.path()).await.unwrap();
    let state = crate::AppState { config: std::sync::Arc::new(config), store, tls: None };
    let r = state.healthcheck().await;
    assert_eq!(r.status(), StatusCode::OK);
    let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
    assert_eq!(&body[..], b"200 OK<br/>mail.example.test");
    // A store that cannot answer gives 503 and says nothing else.
    let r = health_response(false, "mail.example.test");
    assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = axum::body::to_bytes(r.into_body(), 4096).await.unwrap();
    assert_eq!(&body[..], b"503 Service Unavailable");
}

#[tokio::test(start_paused = true)]
async fn probe_needs_an_answer_within_the_deadline() {
    let one = Duration::from_secs(1);
    assert!(probe(async { Ok::<_, ex_store::Error>(()) }, one).await);
    assert!(probe(async { Err::<(), _>(ex_store::Error::NotFound) }, one).await);
    assert!(!probe(async { Err::<(), _>(ex_store::Error::Invalid("x".into())) }, one).await);
    assert!(!probe(std::future::pending::<Result<(), ex_store::Error>>(), one).await);
    let slow = async {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        Ok::<_, ex_store::Error>(())
    };
    assert!(!probe(slow, one).await);
}
