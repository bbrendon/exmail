//! The SMTP protocol logs: CSV files `RECV<yyyymmddhh>-<n>.LOG` (SMTP Receive Protocol Log) and
//! `SEND<yyyymmddhh>-<n>.LOG` (SMTP Send Protocol Log) with one row per protocol event of a session.
//!

use chrono::{DateTime, Utc};
use std::{
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

/// `SmtpProtocolLog.Fields`.
pub const FIELDS: [&str; 9] = [
    "date-time",
    "connector-id",
    "session-id",
    "sequence-number",
    "local-endpoint",
    "remote-endpoint",
    "event",
    "data",
    "context",
];
pub const SOFTWARE: &str = "Microsoft Exchange Server";
/// The version of the transport assembly (`Assembly.GetExecutingAssembly().GetName().Version`), as the lab writes it.
pub const VERSION: &str = "15.0.0.0";

/// `ReceiveProtocolLogMaxAge` / `SendProtocolLogMaxAge`.
pub const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// `...ProtocolLogMaxDirectorySize`: 250 MB.
pub const MAX_DIRECTORY_SIZE: u64 = 250 * 1024 * 1024;
/// `...ProtocolLogMaxFileSize`: 10 MB.
pub const MAX_FILE_SIZE: u64 = 10 * 1024 * 1024;
/// `AsyncLog.MaximumQueueSize`.
const QUEUE: usize = 50_000;

/// Which log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Receive,
    Send,
}

impl Kind {
    /// The file name prefix (`SmtpInComponent`, `LoggingComponent`).
    pub fn prefix(self) -> &'static str {
        match self {
            Kind::Receive => "RECV",
            Kind::Send => "SEND",
        }
    }

    pub fn log_type(self) -> &'static str {
        match self {
            Kind::Receive => "SMTP Receive Protocol Log",
            Kind::Send => "SMTP Send Protocol Log",
        }
    }

    /// The folder under `ProtocolLog`.
    pub fn dir_name(self) -> &'static str {
        match self {
            Kind::Receive => "SmtpReceive",
            Kind::Send => "SmtpSend",
        }
    }
}

/// The transport service that owns the connector: the Front End Transport service logs under `Logs\FrontEnd`, the
/// Transport (hub) service under `Logs\Hub`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    FrontEnd,
    Hub,
}

impl Role {
    /// A connector's `TransportRole` (`FrontendTransport`, `HubTransport`).
    pub fn of_connector(transport_role: &str) -> Role {
        if transport_role.eq_ignore_ascii_case("FrontendTransport") { Role::FrontEnd } else { Role::Hub }
    }

    fn dir_name(self) -> &'static str {
        match self {
            Role::FrontEnd => "FrontEnd",
            Role::Hub => "Hub",
        }
    }
}

/// `<data dir>/TransportRoles/Logs/<FrontEnd|Hub>/ProtocolLog/<SmtpReceive|SmtpSend>`, like the folders under the Exchange
/// install path (`Get-FrontendTransportService | fl ReceiveProtocolLogPath`).
pub fn default_dir(data_dir: &Path, role: Role, kind: Kind) -> PathBuf {
    data_dir.join("TransportRoles").join("Logs").join(role.dir_name()).join("ProtocolLog").join(kind.dir_name())
}

/// Retention and size limits of one log directory.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_age: Duration,
    pub max_file_size: u64,
    pub max_directory_size: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_age: MAX_AGE, max_file_size: MAX_FILE_SIZE, max_directory_size: MAX_DIRECTORY_SIZE }
    }
}

/// `Utf8Csv.Escape` with `escapeLineBreaks`: a field with a comma or a double quote is quoted (quotes doubled), CR and LF
/// become the two characters `\r` and `\n`.
pub fn escape(data: &[u8]) -> Vec<u8> {
    let quote = data.iter().any(|b| matches!(b, b'"' | b','));
    let mut out = Vec::with_capacity(data.len() + 2);
    if quote {
        out.push(b'"');
    }
    for &b in data {
        match b {
            b'"' => out.extend_from_slice(b"\"\""),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\n' => out.extend_from_slice(b"\\n"),
            _ => out.push(b),
        }
    }
    if quote {
        out.push(b'"');
    }
    out
}

/// `LogRowFormatter.Format(DateTime)`: `2026-12-14T23:00:45.465Z`.
pub fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn endpoint(a: Option<SocketAddr>) -> String {
    // `IPEndPoint.ToString`: `10.0.0.1:25`, `[::1]:25`; an IPv4 client on a dual-stack socket shows as IPv4.
    a.map(|a| SocketAddr::new(a.ip().to_canonical(), a.port()).to_string()).unwrap_or_default()
}

/// The text of the log's `SmtpProtocolLogSession.LogEvent` rows: `data` is split at CRLF into one row each.
pub fn lines(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < data.len() {
        match data[start..].iter().position(|&b| b == b'\n') {
            Some(p) if p > 0 && data[start + p - 1] == b'\r' => {
                if p >= 2 {
                    out.push(&data[start..start + p - 1]);
                }
                start += p + 1;
            }
            Some(p) => {
                // A bare LF: part of the line (`GetLine` looks for CRLF).
                let rest = &data[start + p + 1..];
                match rest.windows(2).position(|w| w == b"\r\n") {
                    Some(q) => {
                        out.push(&data[start..start + p + 1 + q]);
                        start += p + 1 + q + 2;
                    }
                    None => {
                        out.push(&data[start..]);
                        start = data.len();
                    }
                }
            }
            None => {
                out.push(&data[start..]);
                start = data.len();
            }
        }
    }
    out
}

/// One protocol event.
pub struct Row<'a> {
    pub ts: DateTime<Utc>,
    pub connector: &'a str,
    pub session: &'a str,
    pub seq: u32,
    pub local: Option<SocketAddr>,
    pub remote: Option<SocketAddr>,
    /// `+` connect, `-` disconnect, `>` sent, `<` received, `*` information.
    pub event: char,
    pub data: Option<&'a [u8]>,
    pub context: Option<&'a str>,
}

impl Row<'_> {
    /// The CSV line with its CRLF.
    pub fn format(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(160 + self.data.map_or(0, <[u8]>::len));
        let field = |o: &mut Vec<u8>, v: &[u8]| {
            o.extend_from_slice(&escape(v));
            o.push(b',');
        };
        field(&mut o, stamp(self.ts).as_bytes());
        field(&mut o, self.connector.as_bytes());
        field(&mut o, self.session.as_bytes());
        field(&mut o, self.seq.to_string().as_bytes());
        field(&mut o, endpoint(self.local).as_bytes());
        field(&mut o, endpoint(self.remote).as_bytes());
        field(&mut o, self.event.to_string().as_bytes());
        field(&mut o, self.data.unwrap_or_default());
        o.extend_from_slice(&escape(self.context.unwrap_or_default().as_bytes()));
        o.extend_from_slice(b"\r\n");
        o
    }
}

/// `LogHeaderFormatter.Write` for a log that is not CSV-compatible: BOM, then the `#` lines.
fn header(kind: Kind, now: DateTime<Utc>) -> Vec<u8> {
    let mut h = vec![0xEF, 0xBB, 0xBF];
    h.extend_from_slice(
        format!(
            "#Software: {SOFTWARE}\r\n#Version: {VERSION}\r\n#Log-type: {}\r\n#Date: {}\r\n#Fields: {}\r\n",
            kind.log_type(),
            stamp(now),
            FIELDS.join(",")
        )
        .as_bytes(),
    );
    h
}

/// The files of one directory (`LogDirectory`): the current file, rolled when it is larger than the maximum or the hour
/// changes; old files go when a file is opened.
pub struct Files {
    dir: PathBuf,
    kind: Kind,
    limits: Limits,
    cur: Option<Current>,
}

struct Current {
    out: std::io::BufWriter<std::fs::File>,
    series: String,
    size: u64,
}

impl Files {
    pub fn new(dir: impl Into<PathBuf>, kind: Kind, limits: Limits) -> Files {
        Files { dir: dir.into(), kind, limits, cur: None }
    }

    fn name(&self, series: &str, n: u32) -> PathBuf {
        self.dir.join(format!("{}{series}-{n}.LOG", self.kind.prefix()))
    }

    /// Appends one row stamped `ts`.
    pub fn write(&mut self, ts: DateTime<Utc>, row: &[u8]) -> std::io::Result<()> {
        let series = ts.format("%Y%m%d%H").to_string();
        let roll = match &self.cur {
            Some(c) => c.series != series || (self.limits.max_file_size > 0 && c.size > self.limits.max_file_size),
            None => true,
        };
        if roll {
            self.open(ts, series)?;
        }
        let c = self.cur.as_mut().expect("opened");
        c.out.write_all(row)?;
        c.size += row.len() as u64;
        Ok(())
    }

    pub fn flush(&mut self) {
        if let Some(c) = &mut self.cur {
            let _ = c.out.flush();
        }
    }

    /// `LogDirectory.GetLogFile`: quota and age first, then the last file of the series that is not too large (or the next
    /// instance), with a header when it is new.
    fn open(&mut self, ts: DateTime<Utc>, series: String) -> std::io::Result<()> {
        if let Some(mut old) = self.cur.take() {
            let _ = old.out.flush();
        }
        std::fs::create_dir_all(&self.dir)?;
        let mut n = self.last_instance(&series).unwrap_or(1);
        loop {
            let path = self.name(&series, n);
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            if self.limits.max_file_size > 0 && size > self.limits.max_file_size {
                n += 1;
                continue;
            }
            let file = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
            let mut out = std::io::BufWriter::with_capacity(64 * 1024, file);
            let mut size = size;
            if size == 0 {
                let h = header(self.kind, ts);
                out.write_all(&h)?;
                size = h.len() as u64;
            }
            self.cur = Some(Current { out, series, size });
            self.clean(ts, &path);
            return Ok(());
        }
    }

    fn last_instance(&self, series: &str) -> Option<u32> {
        let head = format!("{}{series}-", self.kind.prefix());
        std::fs::read_dir(&self.dir)
            .ok()?
            .filter_map(Result::ok)
            .filter_map(|f| {
                let name = f.file_name().to_string_lossy().into_owned();
                name.strip_prefix(&head)?.strip_suffix(".LOG")?.parse::<u32>().ok()
            })
            .max()
    }

    /// `EnforceDirectorySizeQuota` (oldest files first while the directory is over its size) and `DeleteOldLogFiles`
    /// (files whose hour is older than the maximum age). The age of a file is the date in its name. The file being
    /// written is the newest and is never removed.
    fn clean(&self, now: DateTime<Utc>, keep: &Path) {
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return };
        let head = self.kind.prefix();
        // (hour, instance, path, size)
        let mut files: Vec<(DateTime<Utc>, u32, PathBuf, u64)> = rd
            .filter_map(Result::ok)
            .filter_map(|f| {
                let name = f.file_name().to_string_lossy().into_owned();
                let rest = name.strip_prefix(head)?.strip_suffix(".LOG")?;
                let (series, n) = rest.split_once('-')?;
                let hour = chrono::NaiveDateTime::parse_from_str(&format!("{series}0000"), "%Y%m%d%H%M%S").ok()?.and_utc();
                Some((hour, n.parse().ok()?, f.path(), f.metadata().ok()?.len()))
            })
            .collect();
        files.sort_by_key(|f| (f.0, f.1));
        let mut total: u64 = files.iter().map(|f| f.3).sum();
        let cutoff = chrono::Duration::from_std(self.limits.max_age).ok().and_then(|a| now.checked_sub_signed(a));
        for (hour, _, path, len) in files {
            if path == keep {
                continue;
            }
            if total > self.limits.max_directory_size {
                if std::fs::remove_file(&path).is_ok() {
                    total -= len;
                }
            } else if cutoff.is_some_and(|c| hour < c) {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

enum Msg {
    Row(DateTime<Utc>, Vec<u8>),
    Flush(mpsc::SyncSender<()>),
}

/// One log directory with its background writer (`AsyncLog`): sessions queue rows and never wait for the disk. When the
/// queue is full the row is dropped.
pub struct ProtocolLog {
    tx: mpsc::SyncSender<Msg>,
    dropped: AtomicU64,
}

impl ProtocolLog {
    pub fn open(dir: impl Into<PathBuf>, kind: Kind, limits: Limits) -> Arc<ProtocolLog> {
        let (tx, rx) = mpsc::sync_channel::<Msg>(QUEUE);
        let mut files = Files::new(dir, kind, limits);
        std::thread::Builder::new()
            .name("smtp-protocol-log".into())
            .spawn(move || {
                // Rows are written as they come; the file is flushed whenever the queue runs empty, so a busy server
                // writes in batches and an idle one shows its rows at once.
                let mut failed = false;
                while let Ok(first) = rx.recv() {
                    let mut next = Some(first);
                    while let Some(m) = next.take() {
                        match m {
                            Msg::Row(ts, row) => {
                                if let Err(e) = files.write(ts, &row) {
                                    if !failed {
                                        tracing::warn!(error = %e, "SMTP protocol log write failed");
                                    }
                                    failed = true;
                                } else {
                                    failed = false;
                                }
                            }
                            Msg::Flush(ack) => {
                                files.flush();
                                let _ = ack.send(());
                            }
                        }
                        next = rx.try_recv().ok();
                    }
                    files.flush();
                }
                files.flush();
            })
            .expect("spawn protocol log writer");
        Arc::new(ProtocolLog { tx, dropped: AtomicU64::new(0) })
    }

    /// Opens a session. `verbose`: the connector's `ProtocolLoggingLevel` is `Verbose`; at `None` the session is inert.
    pub fn session(
        self: &Arc<Self>,
        connector: &str,
        session_id: u64,
        remote: Option<SocketAddr>,
        local: Option<SocketAddr>,
        verbose: bool,
    ) -> LogSession {
        if !verbose {
            return LogSession(None);
        }
        LogSession(Some(Arc::new(Inner {
            log: self.clone(),
            connector: connector.to_owned(),
            id: format!("{session_id:016X}"),
            remote,
            state: Mutex::new(State { seq: 0, local, connected: false }),
        })))
    }

    fn append(&self, ts: DateTime<Utc>, row: Vec<u8>) {
        if self.tx.try_send(Msg::Row(ts, row)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Rows dropped because the queue was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Waits until every row queued so far is in the file.
    pub fn flush(&self) {
        let (ack, done) = mpsc::sync_channel(1);
        if self.tx.send(Msg::Flush(ack)).is_ok() {
            let _ = done.recv_timeout(Duration::from_secs(30));
        }
    }
}

struct Inner {
    log: Arc<ProtocolLog>,
    connector: String,
    id: String,
    remote: Option<SocketAddr>,
    state: Mutex<State>,
}

struct State {
    seq: u32,
    local: Option<SocketAddr>,
    connected: bool,
}

/// The id of the next session: .NET ticks (100 ns since 0001-01-01) at first use, then counting up, as the 16 hex digits
/// of `08DF5276C7E8F501` are (`SmtpProtocolLog.OpenSession`: `sessionId.ToString("X16")`).
pub fn next_session_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut cur = NEXT.load(Ordering::Relaxed);
    loop {
        let ticks = 621_355_968_000_000_000u64 + (Utc::now().timestamp_micros().max(0) as u64) * 10;
        let next = if cur >= ticks { cur + 1 } else { ticks };
        match NEXT.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(c) => cur = c,
        }
    }
}

/// `SmtpProtocolLogSession`: the rows of one session. Cheap to clone; inert when the level is `None`.
#[derive(Clone)]
pub struct LogSession(Option<Arc<Inner>>);

impl LogSession {
    /// A session that logs nothing.
    pub fn off() -> LogSession {
        LogSession(None)
    }

    pub fn enabled(&self) -> bool {
        self.0.is_some()
    }

    /// Whether `connect` was logged.
    pub fn connected(&self) -> bool {
        self.0.as_ref().is_some_and(|i| i.state.lock().unwrap_or_else(|p| p.into_inner()).connected)
    }

    /// The 16 hex digits of the `session-id` column.
    pub fn id(&self) -> Option<&str> {
        self.0.as_ref().map(|i| i.id.as_str())
    }

    /// `LocalEndPoint` setter: the send log learns its local end once connected.
    pub fn set_local(&self, local: SocketAddr) {
        if let Some(i) = &self.0 {
            let mut s = i.state.lock().unwrap_or_else(|p| p.into_inner());
            s.local.get_or_insert(local);
        }
    }

    fn row(&self, event: char, data: Option<&[u8]>, context: Option<&str>) {
        let Some(i) = &self.0 else { return };
        let ts = Utc::now();
        // The sequence number and the queue order are taken together so rows of one session stay in order.
        let mut s = i.state.lock().unwrap_or_else(|p| p.into_inner());
        let bytes = Row {
            ts,
            connector: &i.connector,
            session: &i.id,
            seq: s.seq,
            local: s.local,
            remote: i.remote,
            event,
            data,
            context,
        }
        .format();
        s.seq += 1;
        i.log.append(ts, bytes);
    }

    /// `SmtpProtocolLogSession.LogEvent`: one row per line of `data` (one row with no data when there is none).
    fn event(&self, event: char, data: Option<&[u8]>, context: Option<&str>) {
        if self.0.is_none() {
            return;
        }
        match data {
            Some(d) if !lines(d).is_empty() => {
                for l in lines(d) {
                    self.row(event, Some(l), context);
                }
            }
            _ => self.row(event, None, context),
        }
    }

    /// `LogConnect`: `+`.
    pub fn connect(&self) {
        if let Some(i) = &self.0 {
            i.state.lock().unwrap_or_else(|p| p.into_inner()).connected = true;
        }
        self.row('+', None, None);
    }

    /// `LogDisconnect`: `-` with the reason (`Local`, `Remote`, `Remote(SocketError)`, `Timeout`, ...).
    pub fn disconnect(&self, reason: &str) {
        self.row('-', None, Some(reason));
    }

    /// `LogReceive(byte[])`: `<`, a line the other side sent.
    pub fn receive(&self, data: &[u8]) {
        if !data.is_empty() {
            self.event('<', Some(data), None);
        }
    }

    /// `LogSend(byte[])`: `>`, a line this side sent.
    pub fn send(&self, data: &[u8]) {
        if !data.is_empty() {
            self.event('>', Some(data), None);
        }
    }

    /// `LogSend(SmtpResponse)` (receive log) / `LogReceive(SmtpResponse)` (send log): the reply on one row. A reply of
    /// several lines is `<code> <enhanced status> <text of every line joined by blanks>`, so a missing enhanced status
    /// leaves two blanks after the code (`250  host Hello [..] SIZE ...`); a single line is `<code> <text>`.
    pub fn response(&self, event: char, code: &str, text: &[String]) {
        if self.0.is_none() {
            return;
        }
        let line = if text.len() > 1 { format!("{code}  {}", text.join(" ")) } else { format!("{code} {}", text.first().map_or("", String::as_str)) };
        self.event(event, Some(line.as_bytes()), None);
    }

    /// `LogInformation(Verbose, data, context)`: `*`. At least one of them must have content.
    pub fn info(&self, data: Option<&[u8]>, context: Option<&str>) {
        if data.is_none_or(<[u8]>::is_empty) && context.is_none_or(str::is_empty) {
            return;
        }
        self.event('*', data.filter(|d| !d.is_empty()), context.filter(|c| !c.is_empty()));
    }

    /// `LogInformation(Verbose, null, text)`.
    pub fn note(&self, text: &str) {
        self.info(None, Some(text));
    }

    /// Waits until the rows so far are in the file (tests, shutdown).
    pub fn flush(&self) {
        if let Some(i) = &self.0 {
            i.log.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 14, h, m, 0).unwrap()
    }

    #[test]
    fn escaping_follows_utf8csv() {
        assert_eq!(escape(b"plain"), b"plain");
        assert_eq!(escape(b"a,b"), b"\"a,b\"");
        assert_eq!(escape(b"say \"hi\""), b"\"say \"\"hi\"\"\"");
        // Line breaks are written as \r \n and do not force quotes.
        assert_eq!(escape(b"a\r\nb"), b"a\\r\\nb");
        assert_eq!(escape(b"a,\nb"), b"\"a,\\nb\"");
        assert_eq!(escape(b""), b"");
    }

    #[test]
    fn data_is_split_into_lines_like_getline() {
        assert_eq!(lines(b"EHLO x"), [b"EHLO x".as_slice()]);
        assert_eq!(lines(b"a\r\nb\r\n"), [b"a".as_slice(), b"b"]);
        assert_eq!(lines(b"a\nb\r\nc"), [b"a\nb".as_slice(), b"c"]);
        assert!(lines(b"").is_empty());
        assert!(lines(b"\r\n").is_empty());
    }

    #[test]
    fn row_has_the_nine_fields() {
        let a: SocketAddr = "192.0.2.104:25".parse().unwrap();
        let b: SocketAddr = "[::ffff:198.51.100.243]:38752".parse().unwrap();
        let r = Row {
            ts: t(23, 0),
            connector: "TEXCH\\Default Frontend TEXCH",
            session: "08DF5276C7E94023",
            seq: 1,
            local: Some(a),
            remote: Some(b),
            event: '>',
            data: Some(b"220 texch.contoso.com Microsoft ESMTP MAIL Service ready at Mon, 14 Dec 2026 15:00:44 -0800"),
            context: None,
        };
        assert_eq!(
            String::from_utf8(r.format()).unwrap(),
            "2026-12-14T23:00:00.000Z,TEXCH\\Default Frontend TEXCH,08DF5276C7E94023,1,192.0.2.104:25,198.51.100.243:38752,>,\"220 texch.contoso.com Microsoft ESMTP MAIL Service ready at Mon, 14 Dec 2026 15:00:44 -0800\",\r\n"
        );
    }

    #[test]
    fn files_get_a_header_roll_hourly_and_by_size_and_old_ones_go() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits { max_file_size: 300, ..Limits::default() };
        let mut f = Files::new(dir.path(), Kind::Receive, limits);
        f.write(t(1, 0), b"first row\r\n").unwrap();
        f.write(t(1, 30), b"second row\r\n").unwrap();
        // A new hour starts a new file; a file larger than the maximum starts the next instance.
        f.write(t(2, 0), &vec![b'x'; 400]).unwrap();
        f.write(t(2, 1), b"after the big row\r\n").unwrap();
        f.flush();
        let mut names: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["RECV2026121401-1.LOG", "RECV2026121402-1.LOG", "RECV2026121402-2.LOG"]);
        let first = std::fs::read(dir.path().join("RECV2026121401-1.LOG")).unwrap();
        let text = String::from_utf8(first[3..].to_vec()).unwrap();
        assert_eq!(&first[..3], [0xEF, 0xBB, 0xBF]);
        assert!(text.starts_with("#Software: Microsoft Exchange Server\r\n#Version: 15.0.0.0\r\n#Log-type: SMTP Receive Protocol Log\r\n#Date: 2026-12-14T01:00:00.000Z\r\n#Fields: date-time,connector-id,session-id,sequence-number,local-endpoint,remote-endpoint,event,data,context\r\n"), "{text}");
        assert!(text.ends_with("first row\r\nsecond row\r\n"), "{text}");
        // Reopening appends to the file of the hour without a second header.
        let mut again = Files::new(dir.path(), Kind::Receive, limits);
        again.write(t(2, 5), b"restart row\r\n").unwrap();
        again.flush();
        let second = std::fs::read_to_string(dir.path().join("RECV2026121402-2.LOG")).unwrap();
        assert_eq!(second.matches("#Software").count(), 1);
        assert!(second.ends_with("after the big row\r\nrestart row\r\n"), "{second}");

        // Age: everything older than the limit goes when the next file is opened (not the one being opened).
        let old = Limits { max_age: Duration::ZERO, ..limits };
        let mut c = Files::new(dir.path(), Kind::Receive, old);
        c.write(t(3, 0), b"new\r\n").unwrap();
        c.flush();
        let n = std::fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(n, 1, "only the new file is left");
        // The log of the other kind in the same directory is not touched.
        std::fs::write(dir.path().join("SEND2026121400-1.LOG"), "x").unwrap();
        c.clean(t(3, 0), &dir.path().join("RECV2026121403-1.LOG"));
        assert!(dir.path().join("SEND2026121400-1.LOG").exists());
    }

    #[test]
    fn the_directory_quota_removes_the_oldest_files() {
        let dir = tempfile::tempdir().unwrap();
        for h in [1u32, 2, 3] {
            std::fs::write(dir.path().join(format!("SEND20261214{h:02}-1.LOG")), vec![b'a'; 100]).unwrap();
        }
        let limits = Limits { max_directory_size: 250, ..Limits::default() };
        let mut f = Files::new(dir.path(), Kind::Send, limits);
        f.write(t(4, 0), b"row\r\n").unwrap();
        f.flush();
        let mut names: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        // 3 x 100 bytes over 250: the oldest goes.
        assert_eq!(names, ["SEND2026121402-1.LOG", "SEND2026121403-1.LOG", "SEND2026121404-1.LOG"]);
    }

    #[test]
    fn sessions_number_their_rows_and_none_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let log = ProtocolLog::open(dir.path(), Kind::Send, Limits::default());
        let remote: SocketAddr = "10.0.0.9:25".parse().unwrap();
        let off = log.session("c", 1, Some(remote), None, false);
        off.connect();
        let s = log.session("Gateway", 0x08DF5276C7E8F501, Some(remote), None, true);
        s.info(None, Some("attempting to connect"));
        s.set_local("10.0.0.1:40000".parse().unwrap());
        s.connect();
        s.response('<', "250", &["host Hello".into(), "SIZE 100".into()]);
        s.send(b"MAIL FROM:<a@b.test>\r\nRCPT TO:<c@d.test>\r\n");
        s.disconnect("Remote");
        s.flush();
        let name = std::fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap().path();
        let text = std::fs::read_to_string(name).unwrap();
        let rows: Vec<Vec<&str>> = text.lines().filter(|l| !l.starts_with('#') && !l.starts_with('\u{feff}')).map(|l| l.splitn(9, ',').collect()).collect();
        assert_eq!(rows.len(), 6, "{text}");
        let seqs: Vec<&str> = rows.iter().map(|r| r[3]).collect();
        assert_eq!(seqs, ["0", "1", "2", "3", "4", "5"]);
        // The local end is empty until the session connects.
        assert_eq!(rows[0][4], "");
        assert_eq!(rows[1][4], "10.0.0.1:40000");
        assert_eq!((rows[0][1], rows[0][2], rows[0][6]), ("Gateway", "08DF5276C7E8F501", "*"));
        assert!(rows[2][7].starts_with("250  host Hello SIZE 100"), "{:?}", rows[2]);
        assert_eq!((rows[3][6], rows[3][7]), (">", "MAIL FROM:<a@b.test>"));
        assert_eq!(rows[4][7], "RCPT TO:<c@d.test>");
        assert_eq!((rows[5][6], rows[5][8]), ("-", "Remote"));
    }

    #[test]
    fn a_busy_session_rolls_over_to_numbered_files() {
        let dir = tempfile::tempdir().unwrap();
        let limits = Limits { max_file_size: 2000, ..Limits::default() };
        let log = ProtocolLog::open(dir.path(), Kind::Receive, limits);
        let s = log.session("c", 7, Some("10.0.0.9:25".parse().unwrap()), Some("10.0.0.1:25".parse().unwrap()), true);
        for i in 0..60 {
            s.send(format!("250 2.1.5 row number {i} padded to make the files fill up").as_bytes());
        }
        s.flush();
        let mut names: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert!(names.len() >= 3, "{names:?}");
        let hour = Utc::now().format("%Y%m%d%H").to_string();
        // The hour can change while the test runs; instances still count 1, 2, 3 ... within an hour.
        assert!(names.iter().all(|n| n.starts_with("RECV") && n.ends_with(".LOG")), "{names:?}");
        assert!(names.contains(&format!("RECV{hour}-1.LOG")) || names.iter().any(|n| n.ends_with("-1.LOG")), "{names:?}");
        // Every file has its own header and no row is lost or cut in two.
        let mut rows = 0;
        for n in &names {
            let text = std::fs::read_to_string(dir.path().join(n)).unwrap();
            assert!(text.trim_start_matches('\u{feff}').starts_with("#Software:"), "{n}");
            assert!(text.len() < 2000 + 200, "{n} is {} bytes", text.len());
            rows += text.lines().filter(|l| l.contains(",>,250 2.1.5 row number ")).count();
        }
        assert_eq!(rows, 60);
        assert_eq!(log.dropped(), 0);
    }

    #[test]
    fn session_ids_count_up() {
        let a = next_session_id();
        let b = next_session_id();
        assert!(b > a);
        assert_eq!(format!("{a:016X}").len(), 16);
        // 2026 in .NET ticks starts with 08D...
        assert!(format!("{a:016X}").starts_with("08"), "{a:016X}");
    }
}
