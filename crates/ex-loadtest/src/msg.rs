//! Pseudo-random numbers and realistic message generation.

use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}

/// xorshift64*: good enough for load shaping, no dependency.
pub struct Rng(u64);
impl Rng {
    pub fn new(seed: u64) -> Self {
        let mut r = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) ^ 0xD1B54A32D192ED03 ^ (now_ms() as u64) << 20);
        for _ in 0..4 {
            r.next();
        }
        r
    }
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    /// Uniform in [0,1).
    pub fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    /// Exponential with the given mean.
    pub fn exp(&mut self, mean: f64) -> f64 {
        -mean * (1.0 - self.f()).ln()
    }
}

/// Pre-generated bodies, sliced to size per message.
pub struct Pool {
    text: Vec<u8>,
    b64: Vec<u8>,
}

impl Pool {
    pub fn new() -> Self {
        let mut r = Rng::new(7);
        const WORDS: &[&str] = &[
            "meeting", "invoice", "quarterly", "report", "schedule", "please", "review", "attached", "budget", "project", "deadline", "customer", "update",
            "thanks", "regards", "forecast", "contract", "support", "ticket", "release", "server", "migration", "agenda", "minutes", "proposal", "draft",
        ];
        let mut text = Vec::with_capacity(70_000);
        while text.len() < 64 * 1024 {
            let mut line = String::new();
            while line.len() < 66 {
                line.push_str(WORDS[r.below(WORDS.len())]);
                line.push(' ');
            }
            text.extend_from_slice(line.trim_end().as_bytes());
            text.extend_from_slice(b"\r\n");
        }
        // 1 MiB of random bytes as base64, 76 columns.
        let mut raw = vec![0u8; 768 * 1024];
        for c in raw.chunks_mut(8) {
            let v = r.next().to_le_bytes();
            c.copy_from_slice(&v[..c.len()]);
        }
        use base64::Engine;
        let enc = base64::engine::general_purpose::STANDARD.encode(&raw);
        let mut b64 = Vec::with_capacity(enc.len() + enc.len() / 38);
        for l in enc.as_bytes().chunks(76) {
            b64.extend_from_slice(l);
            b64.extend_from_slice(b"\r\n");
        }
        Pool { text, b64 }
    }

    fn slice(src: &[u8], size: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(size + 100);
        while out.len() + src.len() <= size {
            out.extend_from_slice(src);
        }
        let rest = size - out.len();
        // cut at a line boundary
        let cut = src[..rest.min(src.len())].windows(2).rposition(|w| w == b"\r\n").map(|p| p + 2).unwrap_or(0);
        out.extend_from_slice(&src[..cut]);
        out
    }

    /// Message size in bytes: mostly 5-50 KB (log-uniform), `large_share` are 1-5 MB attachments.
    pub fn pick_size(r: &mut Rng, large_share: f64) -> (usize, bool) {
        if r.f() < large_share {
            ((1_000_000.0 + r.f() * 4_000_000.0) as usize, true)
        } else {
            ((5_000.0 * (10f64).powf(r.f())) as usize, false)
        }
    }

    pub fn build(&self, r: &mut Rng, from: &str, to: &str, large_share: f64) -> Msg {
        let (size, large) = Self::pick_size(r, large_share);
        let id = r.next() & 0xFFFF_FFFF_FFFF;
        let mut payload;
        let content_type;
        if large {
            let boundary = format!("=_load_{id:x}");
            payload = Vec::with_capacity(size * 4 / 3 + 1000);
            payload.extend_from_slice(format!("--{boundary}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nSee the attached file.\r\n--{boundary}\r\nContent-Type: application/octet-stream; name=\"data.bin\"\r\nContent-Disposition: attachment; filename=\"data.bin\"\r\nContent-Transfer-Encoding: base64\r\n\r\n").as_bytes());
            payload.extend(Self::slice(&self.b64, size * 4 / 3));
            payload.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
            content_type = format!("multipart/mixed; boundary=\"{boundary}\"");
        } else {
            payload = Self::slice(&self.text, size);
            if payload.is_empty() {
                payload.extend_from_slice(b"hello\r\n");
            }
            content_type = "text/plain; charset=utf-8".to_owned();
        }
        Msg { id, from: from.to_owned(), to: to.to_owned(), content_type, payload, large }
    }
}

pub struct Msg {
    pub id: u64,
    pub from: String,
    pub to: String,
    pub content_type: String,
    pub payload: Vec<u8>,
    pub large: bool,
}

impl Msg {
    /// Headers with the send timestamp embedded in the Subject (`LT<unix ms>.<id>`), taken now.
    pub fn header(&self) -> Vec<u8> {
        let ms = now_ms();
        format!(
            "From: {}\r\nTo: {}\r\nSubject: LT{ms}.{:x}\r\nMessage-ID: <{:x}.{ms}@load.test>\r\nDate: Thu, 01 Jan 2026 00:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: {}\r\n\r\n",
            self.from, self.to, self.id, self.id, self.content_type
        )
        .into_bytes()
    }
}

/// Extracts the send time from a subject like `LT1767225600000.abc`.
pub fn parse_lt(s: &str) -> Option<i64> {
    let i = s.find("LT")? + 2;
    let digits: String = s[i..].chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() < 12 {
        return None;
    }
    digits.parse().ok()
}
