//! Reverse-proxy support: the HAProxy PROXY protocol (v1 and v2) for the TCP mail listeners, and
//! `X-Forwarded-*` handling plus the plain-HTTP guard for the HTTP listeners. See `docs/haproxy.md`.
//!
//! Trust rules: only a TCP peer listed in `[proxy] trusted` may name the real client, in either way.
//! A listener in `proxy_protocol` **requires** the header from a trusted peer and closes everyone else;
//! a trusted peer that sends none is not served either (detecting "no header" is not safe: SMTP, IMAP and
//! POP clients wait for the server's banner, so the only signal would be a timeout).

use axum::{
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use ex_core::config::Proxy;
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt};

/// How long a trusted proxy gets to send the PROXY header after connecting.
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(5);
/// A v1 line is at most 107 bytes including CRLF (spec).
const V1_MAX: usize = 107;
/// v2 payload cap: addresses are at most 216 bytes; the rest is TLVs, which we skip. Anything larger is refused.
const V2_MAX_PAYLOAD: usize = 1024;
const V2_SIG: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";

/// What a PROXY header said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Header {
    /// A relayed connection: the original client (`src`) and the address it connected to (`dst`).
    Proxied { src: SocketAddr, dst: SocketAddr },
    /// v1 `UNKNOWN`, v2 `LOCAL` (the proxy's own health check) or an unspecified/unix family: no client
    /// address; the connection's own addresses apply.
    NoAddress,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProxyError {
    #[error("not a PROXY protocol header")]
    NotProxy,
    #[error("malformed PROXY header: {0}")]
    Malformed(&'static str),
    #[error("PROXY header too large")]
    TooLarge,
    #[error("connection closed or timed out while reading the PROXY header")]
    Io,
}

/// Parses a complete v1 line, including the trailing CRLF.
pub fn parse_v1(line: &[u8]) -> Result<Header, ProxyError> {
    if line.len() > V1_MAX {
        return Err(ProxyError::TooLarge);
    }
    let line = line.strip_suffix(b"\r\n").ok_or(ProxyError::Malformed("v1 line must end in CRLF"))?;
    let text = std::str::from_utf8(line).map_err(|_| ProxyError::Malformed("not ASCII"))?;
    let mut f = text.split(' ');
    if f.next() != Some("PROXY") {
        return Err(ProxyError::NotProxy);
    }
    match f.next() {
        Some("UNKNOWN") => return Ok(Header::NoAddress), // anything may follow; ignored per spec
        Some("TCP4" | "TCP6") => {}
        _ => return Err(ProxyError::Malformed("unknown protocol")),
    }
    let v4 = text.starts_with("PROXY TCP4 ");
    let (src, dst, sp, dp) = match (f.next(), f.next(), f.next(), f.next(), f.next()) {
        (Some(a), Some(b), Some(c), Some(d), None) => (a, b, c, d),
        _ => return Err(ProxyError::Malformed("expected 4 fields after the protocol")),
    };
    let ip = |s: &str| -> Result<IpAddr, ProxyError> {
        let ip: IpAddr = s.parse().map_err(|_| ProxyError::Malformed("bad address"))?;
        (ip.is_ipv4() == v4).then_some(ip).ok_or(ProxyError::Malformed("address family does not match protocol"))
    };
    let port = |s: &str| -> Result<u16, ProxyError> {
        if s.is_empty() || s.len() > 5 || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0')) {
            return Err(ProxyError::Malformed("bad port"));
        }
        s.parse().map_err(|_| ProxyError::Malformed("bad port"))
    };
    Ok(Header::Proxied { src: SocketAddr::new(ip(src)?, port(sp)?), dst: SocketAddr::new(ip(dst)?, port(dp)?) })
}

/// Parses a v2 header: the 16 fixed bytes and the payload that follows them.
pub fn parse_v2(fixed: &[u8; 16], payload: &[u8]) -> Result<Header, ProxyError> {
    if fixed[..12] != V2_SIG {
        return Err(ProxyError::NotProxy);
    }
    if fixed[12] >> 4 != 2 {
        return Err(ProxyError::Malformed("unsupported version"));
    }
    let len = usize::from(u16::from_be_bytes([fixed[14], fixed[15]]));
    if len > V2_MAX_PAYLOAD {
        return Err(ProxyError::TooLarge);
    }
    if payload.len() != len {
        return Err(ProxyError::Malformed("payload length mismatch"));
    }
    match fixed[12] & 0x0f {
        0x0 => return Ok(Header::NoAddress), // LOCAL
        0x1 => {}                            // PROXY
        _ => return Err(ProxyError::Malformed("unknown command")),
    }
    let (ap, p) = (fixed[13], payload);
    match ap >> 4 {
        0x1 if ap & 0x0f == 1 => {
            if p.len() < 12 {
                return Err(ProxyError::Malformed("short IPv4 block"));
            }
            let a = |i: usize| Ipv4Addr::new(p[i], p[i + 1], p[i + 2], p[i + 3]);
            let port = |i: usize| u16::from_be_bytes([p[i], p[i + 1]]);
            Ok(Header::Proxied { src: (a(0), port(8)).into(), dst: (a(4), port(10)).into() })
        }
        0x2 if ap & 0x0f == 1 => {
            if p.len() < 36 {
                return Err(ProxyError::Malformed("short IPv6 block"));
            }
            let a = |i: usize| Ipv6Addr::from(<[u8; 16]>::try_from(&p[i..i + 16]).expect("16 bytes"));
            let port = |i: usize| u16::from_be_bytes([p[i], p[i + 1]]);
            Ok(Header::Proxied { src: (a(0), port(32)).into(), dst: (a(16), port(34)).into() })
        }
        // AF_UNSPEC, AF_UNIX, UDP: nothing we can use as a client address.
        0x0..=0x3 => Ok(Header::NoAddress),
        _ => Err(ProxyError::Malformed("unknown address family")),
    }
}

/// Reads exactly one PROXY header from the start of a stream (v1 or v2) without consuming any byte after it.
pub async fn read_header<R: AsyncRead + Unpin>(r: &mut R) -> Result<Header, ProxyError> {
    let mut first = [0u8; 12];
    r.read_exact(&mut first).await.map_err(|_| ProxyError::Io)?;
    if first == V2_SIG {
        let mut fixed = [0u8; 16];
        fixed[..12].copy_from_slice(&first);
        r.read_exact(&mut fixed[12..]).await.map_err(|_| ProxyError::Io)?;
        let len = usize::from(u16::from_be_bytes([fixed[14], fixed[15]]));
        if len > V2_MAX_PAYLOAD {
            return Err(ProxyError::TooLarge);
        }
        let mut payload = vec![0u8; len];
        r.read_exact(&mut payload).await.map_err(|_| ProxyError::Io)?;
        return parse_v2(&fixed, &payload);
    }
    if !first.starts_with(b"PROXY ") {
        return Err(ProxyError::NotProxy);
    }
    let mut line = first.to_vec();
    while !line.ends_with(b"\r\n") {
        if line.len() >= V1_MAX {
            return Err(ProxyError::TooLarge);
        }
        let b = r.read_u8().await.map_err(|_| ProxyError::Io)?;
        line.push(b);
    }
    parse_v1(&line)
}

/// Decides who the client of a TCP mail connection is. `listener` is the `[listen]` name (`smtp`, `imaps`, ...).
/// Returns `None` when the connection must be closed: the listener requires a PROXY header and the peer is not
/// a trusted proxy, or sent a bad header, or none in time.
pub async fn client_addr<R: AsyncRead + Unpin>(proxy: &Proxy, io: &mut R, peer: SocketAddr, listener: &str) -> Option<SocketAddr> {
    if !proxy.uses_proxy_protocol(listener) {
        return Some(peer);
    }
    if !proxy.is_trusted(peer.ip()) {
        tracing::warn!(%peer, listener, "refusing connection: PROXY protocol listener, peer is not in [proxy] trusted");
        return None;
    }
    match tokio::time::timeout(HEADER_TIMEOUT, read_header(io)).await {
        Ok(Ok(Header::Proxied { src, .. })) => Some(src),
        // Health checks and header-less relays: serve with the proxy's own address.
        Ok(Ok(Header::NoAddress)) => Some(peer),
        Ok(Err(e)) => {
            tracing::warn!(%peer, listener, error = %e, "refusing connection: no valid PROXY header from trusted proxy");
            None
        }
        Err(_) => {
            tracing::warn!(%peer, listener, "refusing connection: PROXY header timeout");
            None
        }
    }
}

// ---------------------------------------------------------------------------------------------- HTTP

/// Per-connection facts the accept loop attaches to every request as an extension.
#[derive(Debug, Clone, Copy)]
pub struct ConnInfo {
    /// The TCP peer.
    pub peer: SocketAddr,
    /// The connection arrived on the TLS listener (`listen.https`).
    pub tls: bool,
}

/// The client behind a request, after applying the proxy rules. Set as a request extension and as the
/// task-local [`CLIENT`] by the dispatcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientInfo {
    /// The client's address (from `X-Forwarded-For` when the TCP peer is a trusted proxy).
    pub ip: IpAddr,
    /// The TCP peer (the proxy, when there is one).
    pub peer: SocketAddr,
    /// The client used HTTPS (from `X-Forwarded-Proto` when the TCP peer is a trusted proxy).
    pub https: bool,
    /// The values above came from a trusted proxy.
    pub via_proxy: bool,
}

tokio::task_local! {
    /// The client of the HTTP request being handled (set by the dispatcher); used for logging.
    pub static CLIENT: ClientInfo;
}

/// The current request's client address, if known.
pub fn current_client() -> Option<IpAddr> {
    CLIENT.try_with(|c| c.ip).ok()
}

/// `X-Forwarded-For`: the rightmost address that is not itself a trusted proxy. An unparseable entry ends the
/// walk (what is left of it cannot be believed), giving the nearest address we do know. If every entry is a
/// trusted proxy the leftmost one is used.
pub fn forwarded_for(headers: &HeaderMap, proxy: &Proxy, peer: IpAddr) -> IpAddr {
    let entries: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect();
    let mut nearest = peer;
    for e in entries.iter().rev() {
        let Some(ip) = parse_forwarded_ip(e) else { return nearest };
        if !proxy.is_trusted(ip) {
            return ip;
        }
        nearest = ip;
    }
    nearest
}

fn parse_forwarded_ip(s: &str) -> Option<IpAddr> {
    let s = s.trim();
    if let Ok(ip) = s.parse::<IpAddr>() {
        return Some(ip);
    }
    if let Ok(sa) = s.parse::<SocketAddr>() {
        return Some(sa.ip());
    }
    s.strip_prefix('[')?.strip_suffix(']')?.parse().ok()
}

/// `X-Forwarded-Proto`: the rightmost recognised value.
pub fn forwarded_https(headers: &HeaderMap) -> Option<bool> {
    let last = headers.get_all("x-forwarded-proto").iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(',')).next_back()?;
    match last.trim().to_ascii_lowercase().as_str() {
        "https" => Some(true),
        "http" => Some(false),
        _ => None,
    }
}

/// Applies the trust rules: `X-Forwarded-*` count only when the TCP peer is in `[proxy] trusted`.
pub fn resolve_client(conn: &ConnInfo, headers: &HeaderMap, proxy: &Proxy) -> ClientInfo {
    if proxy.is_trusted(conn.peer.ip()) {
        ClientInfo {
            ip: forwarded_for(headers, proxy, conn.peer.ip().to_canonical()),
            peer: conn.peer,
            https: forwarded_https(headers).unwrap_or(conn.tls),
            via_proxy: true,
        }
    } else {
        ClientInfo { ip: conn.peer.ip().to_canonical(), peer: conn.peer, https: conn.tls, via_proxy: false }
    }
}

/// The plain-HTTP listener carries Basic credentials in clear text, so it only talks to the local machine
/// and to the trusted reverse proxy.
pub fn plain_http_allowed(peer: IpAddr, proxy: &Proxy) -> bool {
    peer.to_canonical().is_loopback() || proxy.is_trusted(peer)
}

pub fn plain_http_forbidden() -> Response {
    (StatusCode::FORBIDDEN, "Forbidden: this plain-HTTP listener only serves the local machine and trusted reverse proxies.\n").into_response()
}

/// The vdir health-check pages Exchange load balancers probe.
const HEALTH_VDIRS: &[&str] = &["owa", "ews", "microsoft-server-activesync", "mapi", "autodiscover", "oab"];

/// True for `/healthcheck` and `/<vdir>/healthcheck.htm` (case-insensitive).
pub fn is_healthcheck_path(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    let p = p.trim_end_matches('/');
    if p == "/healthcheck" {
        return true;
    }
    p.strip_prefix('/')
        .and_then(|r| r.strip_suffix("/healthcheck.htm"))
        .is_some_and(|v| HEALTH_VDIRS.contains(&v))
}

/// True when `query` (a trivial store query) finishes within `within`. "Not found" is an answer.
pub async fn probe<T>(query: impl std::future::Future<Output = Result<T, ex_store::Error>>, within: Duration) -> bool {
    match tokio::time::timeout(within, query).await {
        Ok(Ok(_)) | Ok(Err(ex_store::Error::NotFound)) => true,
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "health check: store query failed");
            false
        }
        Err(_) => {
            tracing::warn!("health check: store query timed out");
            false
        }
    }
}

/// The probe response: Exchange's body is `200 OK<br/>` and the server name; failures say nothing else.
pub fn health_response(ok: bool, hostname: &str) -> Response {
    let (status, body) = if ok {
        (StatusCode::OK, format!("200 OK<br/>{}", hostname.replace(['<', '>', '&'], "")))
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "503 Service Unavailable".to_owned())
    };
    let mut r = (status, body).into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, "text/html".parse().expect("static header"));
    h.insert(header::CACHE_CONTROL, "no-cache".parse().expect("static header"));
    r
}

impl crate::AppState {
    /// Unauthenticated load-balancer probe: 200 when the store answers a trivial query within a second,
    /// 503 otherwise.
    pub async fn healthcheck(&self) -> Response {
        health_response(probe(self.store.account(0), Duration::from_secs(1)).await, &self.config.hostname)
    }
}

#[cfg(test)]
mod tests;
