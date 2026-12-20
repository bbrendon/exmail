//! One log event, one line. tracing-subscriber escapes ANSI control characters in field values but not CR or LF,
//! and many logged values come from clients (user names from Basic, NTLM, SASL and IMAP LOGIN, user agents,
//! paths). journald starts a new entry at every LF on the service's stdout, so a user name holding a newline
//! could write a line of its own, e.g. a forged "authentication failed ... client=<any IP>" that fail2ban would
//! act on. The fmt layer writes each event with one `write_all` of the whole formatted line; this writer escapes
//! every CR and every LF except the one that ends the event.

use std::io::{self, Write};

pub struct OneLine<W>(pub W);

impl<W: Write> Write for OneLine<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write_all(buf)?;
        Ok(buf.len())
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        let (body, end) = match buf.split_last() {
            Some((b'\n', body)) => (body, &b"\n"[..]),
            _ => (buf, &b""[..]),
        };
        if !body.iter().any(|&b| b == b'\n' || b == b'\r') {
            return self.0.write_all(buf);
        }
        let mut out = Vec::with_capacity(buf.len() + 16);
        for &b in body {
            match b {
                b'\n' => out.extend_from_slice(b"\\n"),
                b'\r' => out.extend_from_slice(b"\\r"),
                _ => out.push(b),
            }
        }
        out.extend_from_slice(end);
        self.0.write_all(&out)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::OneLine;
    use std::io::Write;

    fn through(s: &str) -> String {
        let mut w = OneLine(Vec::new());
        w.write_all(s.as_bytes()).unwrap();
        String::from_utf8(w.0).unwrap()
    }

    #[test]
    fn plain_line_unchanged() {
        assert_eq!(through("INFO x: ok user=a\n"), "INFO x: ok user=a\n");
    }

    #[test]
    fn injected_newline_stays_on_one_line() {
        let forged = "INFO ex_http: authentication failed user=a\n2026-01-01T00:00:00Z  INFO ex_http: authentication failed user=b client=192.0.2.9 error=x\r\n client=198.51.100.1 error=e\n";
        let out = through(forged);
        assert_eq!(out.matches('\n').count(), 1);
        assert!(out.ends_with(" client=198.51.100.1 error=e\n"));
        assert!(out.contains("user=a\\n2026") && out.contains("error=x\\r\\n client="));
    }

    #[test]
    fn tracing_event_with_newline_in_field() {
        let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = buf.clone();
        let sub = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || OneLine(SinkRef(sink.clone())))
            .finish();
        tracing::subscriber::with_default(sub, || {
            tracing::info!(user = %"x\nINFO forged client=192.0.2.1", client = %"198.51.100.7", "authentication failed");
        });
        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.contains("user=x\\nINFO forged client=192.0.2.1 client=198.51.100.7"), "{text}");
    }

    struct SinkRef(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for SinkRef {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}
