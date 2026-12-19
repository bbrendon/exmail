//! Progress display on stderr: a status line updated in place on a terminal, a plain line every 30 seconds
//! otherwise. Result lines and the summary stay on stdout / unchanged; this module only adds to stderr.

use std::{
    io::{IsTerminal, Write},
    pin::Pin,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// What the user asked for with `--progress`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum ProgressMode {
    /// A status line in place on a terminal, a plain line every 30 s otherwise.
    #[default]
    Auto,
    /// Always plain lines (every 30 s).
    Plain,
    /// No progress output.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Tty,
    Plain,
    Off,
}

/// Seconds without a byte from the server after which the status says so.
pub const STALL_SECS: u64 = 10;

// ---------------------------------------------------------------------------- network activity

/// Bytes the transport received, and when; lets the status tell "working" from "waiting for the server".
pub mod net {
    use super::*;

    static LAST_RX_MS: AtomicU64 = AtomicU64::new(0);
    static REQ_START_MS: AtomicU64 = AtomicU64::new(0);
    static INFLIGHT: AtomicU64 = AtomicU64::new(0);

    fn now_ms() -> u64 {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    }

    pub(crate) fn received() {
        LAST_RX_MS.store(now_ms(), Ordering::Relaxed);
    }

    /// Marks a request as in flight until the guard is dropped.
    pub(crate) struct Inflight;

    pub(crate) fn request() -> Inflight {
        REQ_START_MS.store(now_ms(), Ordering::Relaxed);
        INFLIGHT.fetch_add(1, Ordering::Relaxed);
        Inflight
    }

    impl Drop for Inflight {
        fn drop(&mut self) {
            INFLIGHT.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Seconds since the last byte arrived (or the request started) while a request is in flight.
    pub fn silent_secs() -> Option<u64> {
        if INFLIGHT.load(Ordering::Relaxed) == 0 {
            return None;
        }
        let last = LAST_RX_MS.load(Ordering::Relaxed).max(REQ_START_MS.load(Ordering::Relaxed));
        Some(now_ms().saturating_sub(last) / 1000)
    }
}

/// Wraps a connection and notes every read.
pub(crate) struct Counting<T>(pub T);

impl<T: AsyncRead + Unpin> AsyncRead for Counting<T> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.0).poll_read(cx, buf);
        if matches!(&r, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            net::received();
        }
        r
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Counting<T> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

// ---------------------------------------------------------------------------- the display

struct St {
    mailbox: String,
    phase: Option<String>,
    folder: Option<String>,
    folder_done: u64,
    folder_total: Option<u64>,
    folder_bytes: u64,
    folders_done: u64,
    folders_total: u64,
    items: u64,
    bytes: u64,
    started: Instant,
    /// Counters at the previous sample, for the rates over the last interval.
    last: (Instant, u64, u64),
    last_plain: Instant,
    /// A status line is on the terminal and must be cleared before anything else is printed.
    shown: bool,
    /// The old server asked us to wait: until when, and why.
    wait: Option<(Instant, String)>,
    ips: f64,
    bps: f64,
}

struct Inner {
    kind: Kind,
    interval: Duration,
    st: Mutex<St>,
}

/// Cloneable handle; the default shows nothing.
#[derive(Clone)]
pub struct Progress {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Progress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Progress").field("kind", &self.inner.kind).finish()
    }
}

impl Default for Progress {
    fn default() -> Self {
        Self::with_kind(Kind::Off, Duration::from_secs(30))
    }
}

pub(crate) fn mib(b: u64) -> f64 {
    b as f64 / 1048576.0
}

fn terminal_width() -> usize {
    #[cfg(unix)]
    {
        let mut ws = libc::winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: TIOCGWINSZ fills the struct we pass.
        if unsafe { libc::ioctl(2, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 {
            return ws.ws_col as usize;
        }
    }
    std::env::var("COLUMNS").ok().and_then(|v| v.parse().ok()).filter(|w| *w > 0).unwrap_or(80)
}

fn elapsed_text(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}h{:02}m", s / 3600, s % 3600 / 60) } else if s >= 60 { format!("{}m{:02}s", s / 60, s % 60) } else { format!("{s}s") }
}

/// Keeps the tail of a long folder path (the part that tells folders apart).
fn shorten(path: &str, max: usize) -> String {
    let n = path.chars().count();
    if n <= max {
        return path.to_owned();
    }
    let tail: String = path.chars().skip(n - (max - 1)).collect();
    format!("…{tail}")
}

impl Progress {
    fn with_kind(kind: Kind, interval: Duration) -> Self {
        let now = Instant::now();
        Self {
            inner: Arc::new(Inner {
                kind,
                interval,
                st: Mutex::new(St {
                    mailbox: String::new(),
                    phase: None,
                    folder: None,
                    folder_done: 0,
                    folder_total: None,
                    folder_bytes: 0,
                    folders_done: 0,
                    folders_total: 0,
                    items: 0,
                    bytes: 0,
                    started: now,
                    last: (now, 0, 0),
                    last_plain: now,
                    shown: false,
                    wait: None,
                    ips: 0.0,
                    bps: 0.0,
                }),
            }),
        }
    }

    /// `interval`: seconds between plain lines (30 by default); a terminal updates once a second.
    pub fn new(mode: ProgressMode, quiet: bool, interval: Option<Duration>) -> Self {
        let tty = std::io::stderr().is_terminal();
        let kind = match (quiet, mode) {
            (true, _) | (_, ProgressMode::None) => Kind::Off,
            (_, ProgressMode::Plain) => Kind::Plain,
            (_, ProgressMode::Auto) => {
                if tty {
                    Kind::Tty
                } else {
                    Kind::Plain
                }
            }
        };
        Self::with_kind(kind, interval.unwrap_or(if kind == Kind::Tty { Duration::from_secs(1) } else { Duration::from_secs(30) }))
    }

    pub fn enabled(&self) -> bool {
        self.inner.kind != Kind::Off
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, St> {
        self.inner.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn clear_locked(&self, st: &mut St) {
        if st.shown {
            let _ = write!(std::io::stderr(), "\r\x1b[K");
            st.shown = false;
        }
    }

    /// Removes the in-place status line (before something else is printed).
    pub fn clear(&self) {
        let mut st = self.lock();
        self.clear_locked(&mut st);
    }

    /// Prints a line on stderr without interleaving with the status line.
    pub fn line(&self, msg: &str) {
        let mut st = self.lock();
        self.clear_locked(&mut st);
        let _ = writeln!(std::io::stderr(), "{msg}");
    }

    /// A phase that can take long without other output: one line, and the status says it until folders start.
    pub fn phase(&self, msg: &str) {
        if !self.enabled() {
            return;
        }
        let mut st = self.lock();
        self.clear_locked(&mut st);
        let _ = writeln!(std::io::stderr(), "{msg}");
        st.phase = Some(msg.to_owned());
        st.folder = None;
    }

    pub fn begin_mailbox(&self, source: &str) {
        let mut st = self.lock();
        st.mailbox = source.to_owned();
        st.folders_done = 0;
        st.folders_total = 0;
        st.folder = None;
    }

    /// The mailbox is done (or failed): nothing is in progress any more.
    pub fn end_mailbox(&self) {
        let mut st = self.lock();
        st.folder = None;
        st.phase = None;
        self.clear_locked(&mut st);
    }

    pub fn set_folders_total(&self, n: u64) {
        let mut st = self.lock();
        st.folders_total = n;
        st.folders_done = 0;
    }

    /// `done` items of the folder were handled by earlier runs; `total` is the source's item count when known.
    pub fn begin_folder(&self, path: &str, done: u64, total: Option<u64>) {
        let mut st = self.lock();
        st.phase = None;
        st.folder = Some(path.to_owned());
        st.folder_done = done;
        st.folder_total = total;
        st.folder_bytes = 0;
    }

    pub fn end_folder(&self) {
        let mut st = self.lock();
        st.folder = None;
        st.folders_done += 1;
    }

    /// One item handled, `bytes` of it copied.
    pub fn item(&self, bytes: u64) {
        let mut st = self.lock();
        st.folder_done += 1;
        st.folder_bytes += bytes;
        st.items += 1;
        st.bytes += bytes;
    }

    /// The status text (one line, not yet truncated). Updates the rates.
    fn status(&self, st: &mut St, prefix: &str, width: usize) -> String {
        let now = Instant::now();
        let dt = now.duration_since(st.last.0).as_secs_f64();
        if dt >= 0.5 {
            st.ips = (st.items - st.last.1) as f64 / dt;
            st.bps = (st.bytes - st.last.2) as f64 / dt;
            st.last = (now, st.items, st.bytes);
        }
        let waiting = st.wait.as_ref().map(|(until, why)| {
            let left = until.saturating_duration_since(now);
            format!("the old server is {why}: resuming in {} (at {})", elapsed_text(left), resume_time(left))
        });
        let silent = net::silent_secs().filter(|s| *s >= STALL_SECS && waiting.is_none());
        let elapsed = elapsed_text(st.started.elapsed());
        let name_max = (width / 3).max(24);
        let rate = match (&waiting, silent) {
            (Some(w), _) => w.clone(),
            (None, Some(s)) => format!("waiting for the server ({s}s)"),
            (None, None) => format!("{:.1} items/s, {:.2} MiB/s", st.ips, mib(st.bps as u64)),
        };
        let mut s = String::from(prefix);
        match (&st.folder, &st.phase) {
            (Some(f), _) => {
                let counts = match st.folder_total {
                    Some(t) => format!("{}/{} items", st.folder_done, t.max(st.folder_done)),
                    None => format!("{} items so far", st.folder_done),
                };
                s += &format!(
                    "{}: {counts}, {:.1} MiB | {rate} | all: {} items, {:.1} MiB, folder {}/{} | {elapsed}",
                    shorten(f, name_max),
                    mib(st.folder_bytes),
                    st.items,
                    mib(st.bytes),
                    (st.folders_done + 1).min(st.folders_total.max(1)),
                    st.folders_total,
                );
            }
            (None, Some(p)) => {
                s += p;
                if let Some(w) = &waiting {
                    s += &format!(" | {w}");
                } else if let Some(sec) = silent {
                    s += &format!(" | waiting for the server ({sec}s)");
                }
                s += &format!(" | {elapsed}");
            }
            (None, None) => s += &elapsed,
        }
        s
    }

    /// Called by the ticker.
    fn tick(&self) {
        let mut st = self.lock();
        if st.folder.is_none() && st.phase.is_none() {
            return;
        }
        match self.inner.kind {
            Kind::Off => {}
            Kind::Tty => {
                let width = terminal_width();
                let mut s = self.status(&mut st, "", width);
                let max = width.saturating_sub(1).max(10);
                if s.chars().count() > max {
                    s = s.chars().take(max - 1).collect::<String>() + "…";
                }
                let _ = write!(std::io::stderr(), "\r{s}\x1b[K");
                let _ = std::io::stderr().flush();
                st.shown = true;
            }
            Kind::Plain => {
                if st.last_plain.elapsed() < self.inner.interval {
                    return;
                }
                st.last_plain = Instant::now();
                let who = if st.mailbox.is_empty() { String::new() } else { format!("[{}] ", st.mailbox) };
                let s = self.status(&mut st, &format!("progress: {who}"), 10_000);
                let _ = writeln!(std::io::stderr(), "{s}");
            }
        }
    }

    /// Starts the ticker task; dropping the guard stops it and clears the status line. Needs a Tokio runtime.
    pub fn start(&self) -> Ticker {
        if !self.enabled() {
            return Ticker { task: None, progress: self.clone() };
        }
        *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.clone());
        let p = self.clone();
        let period = self.inner.interval.min(Duration::from_secs(1)).max(Duration::from_millis(10));
        let task = tokio::spawn(async move {
            let mut iv = tokio::time::interval(period);
            iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            iv.tick().await;
            loop {
                iv.tick().await;
                p.tick();
            }
        });
        Ticker { task: Some(task), progress: self.clone() }
    }
}

/// The display the transport reports waits to (set while a ticker runs).
static ACTIVE: Mutex<Option<Progress>> = Mutex::new(None);

/// Wall-clock `HH:MM` at which a wait of `left` ends.
fn resume_time(left: Duration) -> String {
    (chrono::Local::now() + chrono::Duration::from_std(left).unwrap_or_default()).format("%H:%M").to_string()
}

/// `5 min`, `1 min 30 s`, `45 s`.
pub(crate) fn wait_text(d: Duration) -> String {
    let s = d.as_secs() + u64::from(d.subsec_millis() >= 500);
    match (s / 60, s % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}

/// What the user is told when the old server asks us to wait (`why` is the EWS code or `HTTP busy`).
pub(crate) fn wait_message(wait: Duration, why: &str, attempt: u32, resume_at: &str) -> String {
    let reason = match why {
        "ErrorServerBusy" | "HTTP busy" => "busy".to_owned(),
        other => format!("{other}, a temporary problem"),
    };
    format!("the old server asked us to wait {} ({reason}); resuming at {resume_at} (attempt {attempt})", wait_text(wait))
}

/// Keeps the wait shown in the status line until dropped.
pub(crate) struct WaitGuard(bool);

impl Drop for WaitGuard {
    fn drop(&mut self) {
        if self.0
            && let Some(p) = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone()
        {
            p.lock().wait = None;
        }
    }
}

/// Tells the user the old server asked us to wait: a line on stderr and a countdown in the status line when a progress
/// display runs, a log line otherwise.
pub(crate) fn announce_wait(wait: Duration, why: &str, attempt: u32) -> WaitGuard {
    let msg = wait_message(wait, why, attempt, &resume_time(wait));
    let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    match active {
        Some(p) => {
            p.line(&msg);
            let short = if matches!(why, "ErrorServerBusy" | "HTTP busy") { "busy".to_owned() } else { "having a temporary problem".to_owned() };
            p.lock().wait = Some((Instant::now() + wait, short));
            WaitGuard(true)
        }
        None => {
            tracing::warn!("{msg}");
            WaitGuard(false)
        }
    }
}

pub struct Ticker {
    task: Option<tokio::task::JoinHandle<()>>,
    progress: Progress,
}

impl Drop for Ticker {
    fn drop(&mut self) {
        if let Some(t) = self.task.take() {
            t.abort();
            *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        self.progress.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_paths_keep_their_tail() {
        assert_eq!(shorten("Inbox/a", 24), "Inbox/a");
        let s = shorten("Inbox/prospects/Web Related/kamera_korner", 20);
        assert_eq!(s.chars().count(), 20);
        assert!(s.ends_with("kamera_korner") && s.starts_with('…'));
    }

    #[test]
    fn the_wait_is_told_in_words() {
        assert_eq!(wait_text(Duration::from_millis(299_984)), "5 min");
        assert_eq!(wait_text(Duration::from_secs(90)), "1 min 30 s");
        assert_eq!(wait_text(Duration::from_secs(45)), "45 s");
        assert_eq!(
            wait_message(Duration::from_millis(299_984), "ErrorServerBusy", 1, "14:07"),
            "the old server asked us to wait 5 min (busy); resuming at 14:07 (attempt 1)"
        );
        assert!(wait_message(Duration::from_secs(2), "ErrorMailboxStoreUnavailable", 2, "01:00").contains("temporary problem"));
    }

    #[test]
    fn quiet_and_none_show_nothing() {
        assert!(!Progress::new(ProgressMode::Plain, true, None).enabled());
        assert!(!Progress::new(ProgressMode::None, false, None).enabled());
        assert!(Progress::new(ProgressMode::Plain, false, None).enabled());
    }
}
