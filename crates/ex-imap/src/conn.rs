//! Buffered connection with cancel-safe line reading, command assembly with literals, and STARTTLS.

use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_rustls::TlsAcceptor;

/// Maximum command line length (Exchange `MaxCommandSize`).
pub const MAX_LINE: usize = 10240;
/// Largest literal before authentication.
pub const MAX_LITERAL_PREAUTH: usize = 65536;
/// Largest literal of any command once authenticated, and the largest APPEND message (Exchange default
/// `MaxReceiveSize`, 36 MB).
pub const MAX_APPEND: usize = 36 * 1024 * 1024;

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send + Sync {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + Sync> Io for T {}

pub struct Conn {
    io: Box<dyn Io>,
    rbuf: Vec<u8>,
    wbuf: Vec<u8>,
    pub tls: bool,
}

/// One client command: tag plus the rest of the line, literals encoded as `\0` + u32 BE length + data.
pub struct RawCommand {
    pub tag: String,
    pub rest: Vec<u8>,
    /// Set when the command could not be assembled because a literal exceeds the limit; the tag is still valid.
    pub literal_too_big: bool,
    /// The oversized literal was non-synchronising: its bytes are already on the wire and cannot be skipped, so the
    /// connection ends after the error reply.
    pub desync: bool,
}

impl Conn {
    pub fn new(io: impl Io + 'static, tls: bool) -> Self {
        Self { io: Box::new(io), rbuf: Vec::with_capacity(4096), wbuf: Vec::with_capacity(4096), tls }
    }

    pub fn put(&mut self, b: &[u8]) {
        self.wbuf.extend_from_slice(b);
    }

    pub fn line(&mut self, s: &str) {
        self.wbuf.extend_from_slice(s.as_bytes());
        self.wbuf.extend_from_slice(b"\r\n");
    }

    pub async fn flush(&mut self) -> io::Result<()> {
        if !self.wbuf.is_empty() {
            self.io.write_all(&self.wbuf).await?;
            self.wbuf.clear();
        }
        self.io.flush().await
    }

    /// Flushes when a lot of output has accumulated, so FETCH of many messages stays bounded in memory.
    pub async fn flush_if_big(&mut self) -> io::Result<()> {
        if self.wbuf.len() > 512 * 1024 { self.flush().await } else { Ok(()) }
    }

    /// Cancel-safe: reads more bytes into the buffer.
    async fn fill(&mut self) -> io::Result<()> {
        let n = self.io.read_buf(&mut self.rbuf).await?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }

    /// Reads one line (without the line terminator). Cancel-safe.
    pub async fn read_line(&mut self, max: usize) -> io::Result<Vec<u8>> {
        loop {
            if let Some(pos) = self.rbuf.iter().take(max + 2).position(|&c| c == b'\n') {
                let mut line: Vec<u8> = self.rbuf.drain(..=pos).collect();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(line);
            }
            if self.rbuf.len() > max + 2 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
            }
            self.fill().await?;
        }
    }

    async fn read_bytes(&mut self, n: usize) -> io::Result<Vec<u8>> {
        while self.rbuf.len() < n {
            self.fill().await?;
        }
        Ok(self.rbuf.drain(..n).collect())
    }

    /// The tag of a command line that exceeded `MAX_LINE`: the text up to the first space of what has been received, or
    /// `*` when there is none. Only printable ASCII is echoed.
    pub fn too_long_tag(&self) -> String {
        let head = &self.rbuf[..self.rbuf.len().min(MAX_LINE + 2)];
        match head.iter().position(|&c| c == b' ') {
            Some(p) => head[..p].iter().filter(|c| (0x21..0x7f).contains(*c)).map(|&c| c as char).collect(),
            None => "*".to_owned(),
        }
    }

    /// Reads a full command, answering `+` continuation requests for synchronising literals.
    pub async fn read_command(&mut self, authed: bool) -> io::Result<RawCommand> {
        let mut acc: Vec<u8> = Vec::new();
        let mut literal_too_big = false;
        let mut desync = false;
        loop {
            let line = self.read_line(MAX_LINE).await?;
            let Some((n, nonsync, stem)) = literal_suffix(&line) else {
                acc.extend_from_slice(&line);
                break;
            };
            acc.extend_from_slice(&line[..stem]);
            let limit = if authed { MAX_APPEND } else { MAX_LITERAL_PREAUTH };
            if n > limit {
                // A non-synchronising literal is already on its way; we cannot resynchronise.
                desync = nonsync;
                literal_too_big = true;
                break;
            }
            if !nonsync {
                self.put(b"+ Ready for additional command text.\r\n");
                self.flush().await?;
            }
            let data = self.read_bytes(n).await?;
            acc.push(0);
            acc.extend_from_slice(&(n as u32).to_be_bytes());
            acc.extend_from_slice(&data);
            if acc.len() > MAX_APPEND + MAX_LINE * 4 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "command too large"));
            }
        }
        let (tag, rest) = match acc.iter().position(|&c| c == b' ') {
            Some(p) => (acc[..p].to_vec(), acc[p + 1..].to_vec()),
            None => (acc.clone(), Vec::new()),
        };
        Ok(RawCommand { tag: String::from_utf8_lossy(&tag).into_owned(), rest, literal_too_big, desync })
    }

    /// Switches to TLS in place. Refuses when input is already buffered (plaintext injection protection).
    pub async fn start_tls(&mut self, acceptor: &TlsAcceptor) -> io::Result<()> {
        if !self.rbuf.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "data pipelined after STARTTLS"));
        }
        let old = std::mem::replace(&mut self.io, Box::new(tokio::io::join(tokio::io::empty(), tokio::io::sink())));
        let tls = tokio::time::timeout(std::time::Duration::from_secs(30), acceptor.accept(old))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "TLS handshake timed out"))??;
        self.io = Box::new(tls);
        self.tls = true;
        Ok(())
    }
}

/// Detects a trailing `{n}` / `{n+}`: returns (n, non-synchronising, length of the line before `{`).
fn literal_suffix(line: &[u8]) -> Option<(usize, bool, usize)> {
    let body = line.strip_suffix(b"}")?;
    let open = body.iter().rposition(|&c| c == b'{')?;
    let inner = &body[open + 1..];
    let (digits, nonsync) = match inner.strip_suffix(b"+") {
        Some(d) => (d, true),
        None => (inner, false),
    };
    if digits.is_empty() || digits.len() > 10 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let n: usize = std::str::from_utf8(digits).ok()?.parse().ok()?;
    if n == 0 {
        return None;
    }
    Some((n, nonsync, open))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_detection() {
        assert_eq!(literal_suffix(b"a APPEND x {12}"), Some((12, false, 11)));
        assert_eq!(literal_suffix(b"a APPEND x {12+}"), Some((12, true, 11)));
        assert_eq!(literal_suffix(b"a SEARCH \"{5}\""), None);
        assert_eq!(literal_suffix(b"a X {abc}"), None);
        assert_eq!(literal_suffix(b"a X {}"), None);
        // A literal has at least one byte.
        assert_eq!(literal_suffix(b"a APPEND x {0}"), None);
    }
}
