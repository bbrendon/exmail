//! The case of response header names on the wire.
//!
//! hyper writes every header name in lower case (`http::HeaderName` cannot hold anything else, and the case-map
//! extension that would restore it is private to hyper); IIS writes `X-CalculatedBETarget`, `MS-ASProtocolVersions`,
//! `WWW-Authenticate` ... and a lower-case `request-id` (analysis/live/http-headers/lab-basic.txt). [`CaseIo`]
//! wraps a connection and rewrites the names of each response head hyper writes, same length, nothing else.
//!
//! A response head is recognised as a write that starts with `HTTP/1.x ddd ` and contains the blank line; the
//! rewritten head is queued in the wrapper and written before anything else, so partial writes of the inner stream
//! cannot split it.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// The names whose IIS / Exchange spelling is not plain Title-Case (lab captures, decompiled `web.config` headers).
const SPELLINGS: &[&str] = &[
    "request-id",
    "ETag",
    "WWW-Authenticate",
    "MS-Server-ActiveSync",
    "MS-ASProtocolVersion",
    "MS-ASProtocolVersions",
    "MS-ASProtocolCommands",
    "X-CalculatedBETarget",
    "X-MS-BackOffDuration",
    "X-MS-RP",
    "X-DiagInfo",
    "X-BEServer",
    "X-FEServer",
    "X-AspNet-Version",
    "X-OWA-Version",
    "X-CasErrorCode",
    "X-WSSecurity-Enabled",
    "X-WSSecurity-For",
    "X-OAuth-Enabled",
    "X-SOAP-Enabled",
    "X-MapiHttpCapability",
    "X-RequestType",
    "X-ClientInfo",
    "X-ClientApplication",
    "X-RequestId",
    "X-ResponseCode",
    "X-PendingPeriod",
    "X-ExpirationInfo",
    "X-ServerApplication",
    "X-ElapsedTime",
    "X-StartTime",
    "X-OWA-CorrelationId",
    "X-MS-Diagnostics",
    "X-ClientProxiedBy",
];

/// The spelling IIS gives a header name (`name` in any case).
fn canonical(name: &[u8]) -> Vec<u8> {
    for s in SPELLINGS {
        if s.as_bytes().eq_ignore_ascii_case(name) {
            return s.as_bytes().to_vec();
        }
    }
    // Title-Case after each hyphen: Content-Length, Set-Cookie, Persistent-Auth, X-Powered-By ...
    let mut up = true;
    name.iter()
        .map(|&b| {
            let c = if up { b.to_ascii_uppercase() } else { b.to_ascii_lowercase() };
            up = b == b'-';
            c
        })
        .collect()
}

/// Rewrites the header names of a complete response head (status line to the blank line, inclusive).
fn rewrite_head(head: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(head.len());
    for (i, line) in head.split_inclusive(|&b| b == b'\n').enumerate() {
        match line.iter().position(|&b| b == b':') {
            Some(colon) if i > 0 && !line.starts_with(b" ") && !line.starts_with(b"\t") => {
                out.extend_from_slice(&canonical(&line[..colon]));
                out.extend_from_slice(&line[colon..]);
            }
            _ => out.extend_from_slice(line),
        }
    }
    out
}

fn head_len(buf: &[u8]) -> Option<usize> {
    let b = buf;
    if b.len() < 13 || !b.starts_with(b"HTTP/1.") || b[8] != b' ' || !b[9..12].iter().all(u8::is_ascii_digit) {
        return None;
    }
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

pub struct CaseIo<T> {
    inner: T,
    pending: Vec<u8>,
    sent: usize,
}

impl<T> CaseIo<T> {
    pub fn new(inner: T) -> Self {
        Self { inner, pending: Vec::new(), sent: 0 }
    }
}

impl<T: AsyncWrite + Unpin> CaseIo<T> {
    fn drain(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.sent < self.pending.len() {
            let n = ready!(Pin::new(&mut self.inner).poll_write(cx, &self.pending[self.sent..]))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.sent += n;
        }
        self.pending.clear();
        self.sent = 0;
        Poll::Ready(Ok(()))
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for CaseIo<T> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for CaseIo<T> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        ready!(self.drain(cx))?;
        match head_len(buf) {
            Some(n) => {
                self.pending = rewrite_head(&buf[..n]);
                self.sent = 0;
                // Claimed as written; the queue is written before anything else (poll_write, flush, shutdown).
                let _ = self.drain(cx)?;
                Poll::Ready(Ok(n))
            }
            None => Pin::new(&mut self.inner).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.drain(cx))?;
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.drain(cx))?;
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn names_get_the_spelling_of_iis() {
        let head = b"HTTP/1.1 200 OK\r\ncache-control: private\r\nallow: OPTIONS,POST\r\nrequest-id: a-b\r\nx-calculatedbetarget: texch\r\nms-asprotocolversions: 2.0\r\nx-ms-backoffduration: L/-470\r\nwww-authenticate: Basic realm=\"x:y\"\r\nset-cookie: a=b\r\nx-powered-by: ASP.NET\r\ndate: Sat\r\ncontent-length: 0\r\n\r\n";
        let out = String::from_utf8(rewrite_head(head)).unwrap();
        assert_eq!(
            out,
            "HTTP/1.1 200 OK\r\nCache-Control: private\r\nAllow: OPTIONS,POST\r\nrequest-id: a-b\r\nX-CalculatedBETarget: texch\r\nMS-ASProtocolVersions: 2.0\r\nX-MS-BackOffDuration: L/-470\r\nWWW-Authenticate: Basic realm=\"x:y\"\r\nSet-Cookie: a=b\r\nX-Powered-By: ASP.NET\r\nDate: Sat\r\nContent-Length: 0\r\n\r\n"
        );
    }

    #[tokio::test]
    async fn only_response_heads_are_rewritten() {
        let (a, mut b) = tokio::io::duplex(64);
        let mut io = CaseIo::new(a);
        let writer = tokio::spawn(async move {
            io.write_all(b"HTTP/1.1 200 OK\r\nx-feserver: T\r\ncontent-length: 20\r\n\r\nx-feserver: body-text").await.unwrap();
            // A body chunk that is not a head passes through untouched.
            io.write_all(b"set-cookie: not-a-header").await.unwrap();
            io.shutdown().await.unwrap();
        });
        let mut got = String::new();
        b.read_to_string(&mut got).await.unwrap();
        writer.await.unwrap();
        assert_eq!(got, "HTTP/1.1 200 OK\r\nX-FEServer: T\r\nContent-Length: 20\r\n\r\nx-feserver: body-textset-cookie: not-a-header");
    }
}
