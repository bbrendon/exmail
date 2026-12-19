//! Minimal keep-alive HTTP/1.1 client over TLS.

use crate::net::Conn;
use crate::stats::{LErr, Res};
use base64::Engine;
use std::net::SocketAddr;

pub struct Http {
    addr: SocketAddr,
    conn: Option<Conn>,
    auth: String,
}

impl Http {
    pub fn new(addr: SocketAddr, user: &str, pw: &str) -> Self {
        let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}")));
        Http { addr, conn: None, auth }
    }

    pub async fn request(&mut self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Res<(u16, Vec<u8>)> {
        let reused = self.conn.is_some();
        match self.try_request(method, path, headers, body).await {
            Err(e) if reused && matches!(e.kind, "reset" | "io") => {
                // stale keep-alive connection: one retry on a fresh one
                self.conn = None;
                self.try_request(method, path, headers, body).await
            }
            r => r,
        }
    }

    async fn try_request(&mut self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Res<(u16, Vec<u8>)> {
        if self.conn.is_none() {
            self.conn = Some(Conn::tls(self.addr).await?);
        }
        let r = self.exchange(method, path, headers, body).await;
        if r.is_err() {
            self.conn = None;
        }
        r
    }

    async fn exchange(&mut self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Res<(u16, Vec<u8>)> {
        let mut head = format!("{method} {path} HTTP/1.1\r\nHost: mail.load.test\r\nAuthorization: {}\r\nUser-Agent: exmail-load\r\nContent-Length: {}\r\n", self.auth, body.len());
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let c = self.conn.as_mut().unwrap();
        let mut out = head.into_bytes();
        out.extend_from_slice(body);
        c.send(&out).await?;
        c.flush().await?;
        let status_line = c.line().await?;
        let status: u16 = status_line.split(' ').nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| LErr::proto(format!("bad status line {status_line:?}")))?;
        let (mut len, mut chunked, mut close) = (None, false, false);
        loop {
            let l = c.line().await?;
            if l.is_empty() {
                break;
            }
            let lower = l.to_ascii_lowercase();
            if let Some(v) = lower.strip_prefix("content-length:") {
                len = v.trim().parse::<usize>().ok();
            } else if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
                chunked = true;
            } else if lower.starts_with("connection:") && lower.contains("close") {
                close = true;
            }
        }
        let mut data = Vec::new();
        if chunked {
            loop {
                let l = c.line().await?;
                let n = usize::from_str_radix(l.split(';').next().unwrap_or("").trim(), 16).map_err(|_| LErr::proto(format!("bad chunk size {l:?}")))?;
                if n == 0 {
                    while !c.line().await?.is_empty() {}
                    break;
                }
                data.extend(c.read_n(n).await?);
                c.line().await?;
            }
        } else if let Some(n) = len {
            data = c.read_n(n).await?;
        } else if status != 204 && status != 304 {
            close = true;
        }
        if close {
            self.conn = None;
        }
        Ok((status, data))
    }
}
