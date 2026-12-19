//! Shared counters: per-operation latency, errors by kind, delivery latency.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

pub static CONNS: AtomicI64 = AtomicI64::new(0);
pub static CONNS_PEAK: AtomicI64 = AtomicI64::new(0);

/// Counts one open connection for as long as it lives.
pub struct ConnGuard;
impl ConnGuard {
    pub fn new() -> Self {
        let n = CONNS.fetch_add(1, Ordering::Relaxed) + 1;
        CONNS_PEAK.fetch_max(n, Ordering::Relaxed);
        ConnGuard
    }
}
impl Drop for ConnGuard {
    fn drop(&mut self) {
        CONNS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A failure with a coarse kind (connect, tls, io, timeout, auth, proto, ...).
#[derive(Debug, Clone)]
pub struct LErr {
    pub kind: &'static str,
    pub msg: String,
    /// Already recorded by `Ctx::op` (so the session level does not count it twice).
    pub counted: bool,
}
impl LErr {
    pub fn new(kind: &'static str, msg: impl Into<String>) -> Self {
        LErr { kind, msg: msg.into(), counted: false }
    }
    pub fn proto(msg: impl Into<String>) -> Self {
        Self::new("proto", msg)
    }
}
impl From<std::io::Error> for LErr {
    fn from(e: std::io::Error) -> Self {
        let kind = match e.kind() {
            std::io::ErrorKind::TimedOut => "timeout",
            std::io::ErrorKind::ConnectionRefused => "refused",
            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::UnexpectedEof => "reset",
            _ => "io",
        };
        LErr::new(kind, e.to_string())
    }
}
pub type Res<T> = Result<T, LErr>;

#[derive(Default, Clone)]
pub struct OpAcc {
    pub ok: u64,
    pub err: u64,
    pub win_ok: u64,
    pub win_err: u64,
    pub win: Vec<u32>,
    pub all: Vec<u32>,
}

#[derive(Default)]
struct Inner {
    ops: BTreeMap<String, OpAcc>,
    errors: BTreeMap<String, u64>,
    win_errors: BTreeMap<String, u64>,
    samples: BTreeMap<String, Vec<String>>,
    delivery: BTreeMap<String, OpAcc>,
}

#[derive(Default)]
pub struct Stats {
    inner: Mutex<Inner>,
}

pub struct Window {
    pub ops: BTreeMap<String, OpAcc>,
    pub delivery: BTreeMap<String, OpAcc>,
    pub errors: BTreeMap<String, u64>,
}

pub fn pct(v: &mut [u32], p: f64) -> u32 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[((v.len() - 1) as f64 * p).round() as usize]
}

impl Stats {
    pub fn ok(&self, op: &str, d: Duration) {
        let us = d.as_micros().min(u32::MAX as u128) as u32;
        let mut g = self.inner.lock().unwrap();
        let a = g.ops.entry(op.to_owned()).or_default();
        a.ok += 1;
        a.win_ok += 1;
        a.win.push(us);
        a.all.push(us);
    }
    /// An event without a meaningful latency (long poll completed, ...).
    pub fn count(&self, op: &str) {
        let mut g = self.inner.lock().unwrap();
        let a = g.ops.entry(op.to_owned()).or_default();
        a.ok += 1;
        a.win_ok += 1;
    }
    pub fn err(&self, op: &str, e: &LErr) {
        let key = format!("{op}/{}", e.kind);
        let mut g = self.inner.lock().unwrap();
        let a = g.ops.entry(op.to_owned()).or_default();
        a.err += 1;
        a.win_err += 1;
        *g.errors.entry(key.clone()).or_default() += 1;
        *g.win_errors.entry(key.clone()).or_default() += 1;
        let s = g.samples.entry(key).or_default();
        if s.len() < 3 {
            s.push(e.msg.chars().take(160).collect());
        }
    }
    pub fn delivery(&self, path: &str, ms: i64) {
        let us = (ms.max(0) as u64 * 1000).min(u32::MAX as u64) as u32;
        let mut g = self.inner.lock().unwrap();
        let a = g.delivery.entry(path.to_owned()).or_default();
        a.ok += 1;
        a.win_ok += 1;
        a.win.push(us);
        a.all.push(us);
    }
    /// Returns and resets the interval accumulators.
    pub fn take_window(&self) -> Window {
        let mut g = self.inner.lock().unwrap();
        let take = |m: &mut BTreeMap<String, OpAcc>| {
            let mut out = BTreeMap::new();
            for (k, a) in m.iter_mut() {
                if a.win_ok == 0 && a.win_err == 0 {
                    continue;
                }
                let mut w = OpAcc { win_ok: a.win_ok, win_err: a.win_err, ..Default::default() };
                w.win = std::mem::take(&mut a.win);
                a.win_ok = 0;
                a.win_err = 0;
                out.insert(k.clone(), w);
            }
            out
        };
        let ops = take(&mut g.ops);
        let delivery = take(&mut g.delivery);
        let errors = std::mem::take(&mut g.win_errors);
        Window { ops, delivery, errors }
    }
    pub fn final_view(&self) -> (BTreeMap<String, OpAcc>, BTreeMap<String, OpAcc>, BTreeMap<String, u64>, BTreeMap<String, Vec<String>>) {
        let g = self.inner.lock().unwrap();
        (g.ops.clone(), g.delivery.clone(), g.errors.clone(), g.samples.clone())
    }
}
