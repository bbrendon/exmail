//! The message tracking log: CSV files `MSGTRKyyyymmdd-n.LOG` that the transport writes and `Get-MessageTrackingLog` reads.
//!

use chrono::{DateTime, Utc};
use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

/// `MessageTrackingLogSchema.GetFieldNames`.
pub const FIELDS: [&str; 30] = [
    "date-time",
    "client-ip",
    "client-hostname",
    "server-ip",
    "server-hostname",
    "source-context",
    "connector-id",
    "source",
    "event-id",
    "internal-message-id",
    "message-id",
    "network-message-id",
    "recipient-address",
    "recipient-status",
    "total-bytes",
    "recipient-count",
    "related-recipient-address",
    "reference",
    "message-subject",
    "sender-address",
    "return-path",
    "message-info",
    "directionality",
    "tenant-id",
    "original-client-ip",
    "original-server-ip",
    "custom-data",
    "transport-traffic-type",
    "log-id",
    "schema-version",
];

pub const SOFTWARE: &str = "Microsoft Exchange Server";
pub const VERSION: &str = "15.02.2562.057";
pub const LOG_TYPE: &str = "Message Tracking Log";

/// `ServerSchema.MessageTrackingLogMaxAge`.
pub const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
/// The `MessageTrackingLogMaxFileSize` of an installed server (10 MB).
pub const MAX_FILE_SIZE: u64 = 10 * 1024 * 1024;
/// The `MessageTrackingLogMaxDirectorySize` of an installed server (1000 MB).
pub const MAX_DIRECTORY_SIZE: u64 = 1000 * 1024 * 1024;

/// One row of the log (`MessageTrackingEvent` as the cmdlet shows it).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Event {
    pub timestamp: DateTime<Utc>,
    pub client_ip: String,
    pub client_hostname: String,
    pub server_ip: String,
    pub server_hostname: String,
    pub source_context: String,
    pub connector_id: String,
    /// `MessageTrackingSource`: `SMTP`, `STOREDRIVER`, `DSN`, `ROUTING`, `QUEUE`, ...
    pub source: String,
    /// `MessageTrackingEvent`: `RECEIVE`, `SEND`, `FAIL`, `DSN`, `DELIVER`, `SUBMIT`, `DEFER`, ...
    pub event_id: String,
    pub internal_message_id: String,
    pub message_id: String,
    pub network_message_id: String,
    pub recipients: Vec<String>,
    pub recipient_status: Vec<String>,
    pub total_bytes: Option<i64>,
    pub recipient_count: Option<i64>,
    pub related_recipient_address: String,
    pub reference: Vec<String>,
    pub message_subject: String,
    pub sender: String,
    pub return_path: String,
    pub message_info: String,
    pub directionality: String,
    pub tenant_id: String,
    pub original_client_ip: String,
    pub original_server_ip: String,
    pub custom_data: String,
}

/// A record is one line: a line break in any value is written as the two characters `\r` or `\n`, whatever wrote it.
fn one_line(s: &str) -> String {
    s.replace('\r', "\\r").replace('\n', "\\n")
}

fn csv(field: &str) -> String {
    let field = one_line(field);
    if field.contains([',', '"']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field
    }
}

/// Members are joined with `;`;
/// one that holds `;` or `'` is quoted with `'` (doubled inside).
fn join_list(list: &[String]) -> String {
    list.iter()
        .map(|m| if m.contains([';', '\'']) { format!("'{}'", m.replace('\'', "''")) } else { m.clone() })
        .collect::<Vec<_>>()
        .join(";")
}

fn split_list(s: &str) -> Vec<String> {
    if s.is_empty() {
        return Vec::new();
    }
    let (mut out, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '\'') if chars.peek() == Some(&'\'') => {
                cur.push('\'');
                chars.next();
            }
            (true, '\'') => quoted = false,
            (false, '\'') if cur.is_empty() => quoted = true,
            (false, ';') => out.push(std::mem::take(&mut cur)),
            (_, c) => cur.push(c),
        }
    }
    out.push(cur);
    out
}

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

impl Event {
    pub fn new(event_id: &str, source: &str) -> Event {
        Event {
            timestamp: Utc::now(),
            event_id: event_id.to_owned(),
            source: source.to_owned(),
            ..Event::default()
        }
    }

    /// The CSV row (`LogRowFormatter`): multi-valued fields are joined with `;`.
    pub fn row(&self) -> String {
        let int = |v: Option<i64>| v.map(|n| n.to_string()).unwrap_or_default();
        let cols: [String; 30] = [
            stamp(self.timestamp),
            self.client_ip.clone(),
            self.client_hostname.clone(),
            self.server_ip.clone(),
            self.server_hostname.clone(),
            self.source_context.clone(),
            self.connector_id.clone(),
            self.source.clone(),
            self.event_id.clone(),
            self.internal_message_id.clone(),
            self.message_id.clone(),
            self.network_message_id.clone(),
            join_list(&self.recipients),
            join_list(&self.recipient_status),
            int(self.total_bytes),
            int(self.recipient_count),
            self.related_recipient_address.clone(),
            join_list(&self.reference),
            self.message_subject.clone(),
            self.sender.clone(),
            self.return_path.clone(),
            self.message_info.clone(),
            self.directionality.clone(),
            self.tenant_id.clone(),
            self.original_client_ip.clone(),
            self.original_server_ip.clone(),
            self.custom_data.clone(),
            String::new(),
            String::new(),
            VERSION.to_owned(),
        ];
        cols.iter().map(|c| csv(c)).collect::<Vec<_>>().join(",")
    }

    fn from_columns(c: &[String]) -> Option<Event> {
        let col = |i: usize| c.get(i).cloned().unwrap_or_default();
        let list = |i: usize| -> Vec<String> { c.get(i).map(|s| split_list(s)).unwrap_or_default() };
        let int = |i: usize| c.get(i).and_then(|s| s.parse::<i64>().ok());
        let timestamp = DateTime::parse_from_rfc3339(c.first()?)
            .ok()?
            .with_timezone(&Utc);
        Some(Event {
            timestamp,
            client_ip: col(1),
            client_hostname: col(2),
            server_ip: col(3),
            server_hostname: col(4),
            source_context: col(5),
            connector_id: col(6),
            source: col(7),
            event_id: col(8),
            internal_message_id: col(9),
            message_id: col(10),
            network_message_id: col(11),
            recipients: list(12),
            recipient_status: list(13),
            total_bytes: int(14),
            recipient_count: int(15),
            related_recipient_address: col(16),
            reference: list(17),
            message_subject: col(18),
            sender: col(19),
            return_path: col(20),
            message_info: col(21),
            directionality: col(22),
            tenant_id: col(23),
            original_client_ip: col(24),
            original_server_ip: col(25),
            custom_data: col(26),
        })
    }
}

/// Splits one CSV record (quotes double up inside a quoted field).
fn split_csv(line: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match (quoted, ch) {
            (true, '"') if chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            (true, '"') => quoted = false,
            (false, '"') => quoted = true,
            (false, ',') => out.push(std::mem::take(&mut cur)),
            (_, c) => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// What `Get-MessageTrackingLog` filters by (`GetMessageTrackingLog.BuildCondition`): every given condition must hold.
#[derive(Debug, Clone, Default)]
pub struct Query {
    pub start: Option<DateTime<Utc>>,
    pub end: Option<DateTime<Utc>>,
    pub event_id: Option<String>,
    pub source: Option<String>,
    /// Sender address (any case).
    pub sender: Option<String>,
    /// Any of these addresses is a recipient of the event.
    pub recipients: Vec<String>,
    pub message_id: Option<String>,
    pub internal_message_id: Option<String>,
    pub network_message_id: Option<String>,
    /// The subject contains this text, ignoring case.
    pub subject: Option<String>,
    pub reference: Option<String>,
}

impl Query {
    pub fn matches(&self, e: &Event) -> bool {
        let eq = |want: &Option<String>, have: &str| {
            want.as_ref().is_none_or(|w| w.eq_ignore_ascii_case(have))
        };
        self.start.is_none_or(|s| e.timestamp >= s)
            && self.end.is_none_or(|t| e.timestamp <= t)
            && eq(&self.event_id, &e.event_id)
            && eq(&self.source, &e.source)
            && eq(&self.sender, &e.sender)
            && (self.recipients.is_empty()
                || self
                    .recipients
                    .iter()
                    .any(|w| e.recipients.iter().any(|r| r.eq_ignore_ascii_case(w))))
            && eq(&self.message_id, &e.message_id)
            && eq(&self.internal_message_id, &e.internal_message_id)
            && eq(&self.network_message_id, &e.network_message_id)
            && self
                .subject
                .as_ref()
                .is_none_or(|w| e.message_subject.to_lowercase().contains(&w.to_lowercase()))
            && self
                .reference
                .as_ref()
                .is_none_or(|w| e.reference.iter().any(|r| r.eq_ignore_ascii_case(w)))
    }
}

/// The directory of the tracking log files.
pub struct Log {
    dir: PathBuf,
    max_age: Duration,
    max_file_size: u64,
    max_directory_size: u64,
    lock: Mutex<()>,
}

impl Log {
    pub fn new(dir: impl Into<PathBuf>) -> Log {
        Log {
            dir: dir.into(),
            max_age: MAX_AGE,
            max_file_size: MAX_FILE_SIZE,
            max_directory_size: MAX_DIRECTORY_SIZE,
            lock: Mutex::new(()),
        }
    }

    pub fn with_limits(
        mut self,
        max_age: Duration,
        max_file_size: u64,
        max_directory_size: u64,
    ) -> Log {
        (self.max_age, self.max_file_size, self.max_directory_size) =
            (max_age, max_file_size, max_directory_size);
        self
    }

    /// `<data dir>/TransportRoles/Logs/MessageTracking`, like the folder under the Exchange install path.
    pub fn default_dir(data_dir: &Path) -> PathBuf {
        data_dir
            .join("TransportRoles")
            .join("Logs")
            .join("MessageTracking")
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn header(now: DateTime<Utc>) -> String {
        format!(
            "#Software: {SOFTWARE}\r\n#Version: {VERSION}\r\n#Log-type: {LOG_TYPE}\r\n#Date: {}\r\n#Fields: {}\r\n",
            stamp(now),
            FIELDS.join(",")
        )
    }

    /// The file the next row of a day goes to: `MSGTRK<date>-<n>.LOG`, the first one of the day that is still
    /// below the maximum size.
    fn file_for(&self, day: &str) -> PathBuf {
        for n in 1.. {
            let p = self.dir.join(format!("MSGTRK{day}-{n}.LOG"));
            match std::fs::metadata(&p) {
                Ok(m) if m.len() >= self.max_file_size => continue,
                _ => return p,
            }
        }
        unreachable!()
    }

    /// Appends one event. Failures are logged, never raised: mail flow does not stop for the log.
    pub fn record(&self, e: &Event) {
        if let Err(err) = self.try_record(e) {
            tracing::warn!(error = %err, dir = %self.dir.display(), "message tracking log write failed");
        }
    }

    fn try_record(&self, e: &Event) -> std::io::Result<()> {
        let _g = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        std::fs::create_dir_all(&self.dir)?;
        let path = self.file_for(&e.timestamp.format("%Y%m%d").to_string());
        let new = !path.exists();
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        if new {
            f.write_all(Self::header(e.timestamp).as_bytes())?;
            drop(f);
            self.clean();
            f = std::fs::OpenOptions::new().append(true).open(&path)?;
        }
        f.write_all(format!("{}\r\n", e.row()).as_bytes())
    }

    /// Removes files older than the maximum age, then the oldest ones while the directory is over its size limit
    /// (the log's own `LogCleaner`; the newest file is never removed).
    pub fn clean(&self) {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let mut files: Vec<(PathBuf, std::time::SystemTime, u64)> = rd
            .filter_map(Result::ok)
            .filter(|f| f.file_name().to_string_lossy().starts_with("MSGTRK"))
            .filter_map(|f| {
                f.metadata()
                    .ok()
                    .and_then(|m| Some((f.path(), m.modified().ok()?, m.len())))
            })
            .collect();
        files.sort_by_key(|f| f.1);
        let now = std::time::SystemTime::now();
        files.retain(|(p, t, _)| {
            let old = now.duration_since(*t).is_ok_and(|a| a > self.max_age);
            if old {
                let _ = std::fs::remove_file(p);
            }
            !old
        });
        let mut total: u64 = files.iter().map(|f| f.2).sum();
        for (p, _, len) in files.iter().take(files.len().saturating_sub(1)) {
            if total <= self.max_directory_size {
                break;
            }
            if std::fs::remove_file(p).is_ok() {
                total -= len;
            }
        }
    }

    /// The events that match, oldest first.
    pub fn search(&self, q: &Query) -> Vec<Event> {
        let mut out = Vec::new();
        self.scan(q, |e| {
            out.push(e);
            true
        });
        out.sort_by_key(|e| e.timestamp);
        out
    }

    /// Hands every event that matches to `each`, in file order, reading one line at a time, until `each` answers
    /// false. A line that cannot hold the wanted `message_id` is not parsed.
    pub fn scan(&self, q: &Query, mut each: impl FnMut(Event) -> bool) {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let mut names: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .map(|f| f.path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("MSGTRK"))
            })
            .collect();
        names.sort();
        // (A `"` is doubled inside a CSV field: such an id is left to the full comparison.)
        let needle = q.message_id.as_deref().filter(|m| !m.is_empty() && !m.contains('"')).map(str::as_bytes);
        let mut line = Vec::new();
        for p in names {
            let Ok(file) = std::fs::File::open(&p) else {
                continue;
            };
            let mut reader = std::io::BufReader::new(file);
            loop {
                line.clear();
                if !matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) {
                    break;
                }
                if line.starts_with(b"#") || needle.is_some_and(|n| !line.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))) {
                    continue;
                }
                let text = String::from_utf8_lossy(&line);
                let text = text.trim_end_matches(['\r', '\n']);
                if let Some(e) = Event::from_columns(&split_csv(text)).filter(|e| !text.is_empty() && q.matches(e))
                    && !each(e)
                {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str, sender: &str, rcpt: &str, subject: &str) -> Event {
        let mut e = Event::new(id, "SMTP");
        e.sender = sender.into();
        e.recipients = vec![rcpt.into()];
        e.message_subject = subject.into();
        e
    }

    #[test]
    fn rows_round_trip_with_quoting_and_header() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::new(dir.path());
        let mut e = event("RECEIVE", "a@x.test", "b@y.test", "Hello, \"world\"");
        e.recipients.push("c@y.test".into());
        e.total_bytes = Some(1234);
        log.record(&e);
        let files: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(files.len(), 1);
        let name = files[0].file_name().to_string_lossy().into_owned();
        assert!(
            name.starts_with("MSGTRK") && name.ends_with("-1.LOG"),
            "{name}"
        );
        let text = std::fs::read_to_string(files[0].path()).unwrap();
        assert!(text.starts_with("#Software: Microsoft Exchange Server\r\n#Version: 15.02.2562.057\r\n#Log-type: Message Tracking Log\r\n#Date: "), "{text}");
        assert!(text.contains("#Fields: date-time,client-ip,client-hostname,server-ip,server-hostname,source-context,connector-id,source,event-id,"));
        let got = log.search(&Query::default());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].recipients, ["b@y.test", "c@y.test"]);
        assert_eq!(got[0].message_subject, "Hello, \"world\"");
        assert_eq!(got[0].total_bytes, Some(1234));
    }

    #[test]
    fn query_conditions() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::new(dir.path());
        log.record(&event(
            "RECEIVE",
            "a@x.test",
            "b@y.test",
            "Quarterly Report",
        ));
        log.record(&event("SEND", "a@x.test", "c@z.test", "Quarterly Report"));
        log.record(&event("RECEIVE", "d@x.test", "b@y.test", "Lunch"));
        let n = |q: Query| log.search(&q).len();
        assert_eq!(
            n(Query {
                event_id: Some("receive".into()),
                ..Query::default()
            }),
            2
        );
        assert_eq!(
            n(Query {
                sender: Some("A@X.test".into()),
                ..Query::default()
            }),
            2
        );
        assert_eq!(
            n(Query {
                recipients: vec!["c@z.test".into(), "nobody@y.test".into()],
                ..Query::default()
            }),
            1
        );
        assert_eq!(
            n(Query {
                subject: Some("report".into()),
                ..Query::default()
            }),
            2
        );
        assert_eq!(
            n(Query {
                start: Some(Utc::now() + chrono::Duration::hours(1)),
                ..Query::default()
            }),
            0
        );
        assert_eq!(
            n(Query {
                end: Some(Utc::now() + chrono::Duration::hours(1)),
                event_id: Some("SEND".into()),
                ..Query::default()
            }),
            1
        );
    }

    #[test]
    fn a_line_break_in_any_field_cannot_forge_a_row() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::new(dir.path());
        let forged = "x\r\n2026-01-01T00:00:00.000Z,,,,,,,SMTP,FAIL,1,<forged@x.test>";
        let mut e = event("DELIVER", forged, forged, forged);
        e.recipient_status = vec![forged.to_owned(), "a;b\nc'".to_owned()];
        e.message_id = "<m@x.test>\rrest".into();
        e.client_hostname = "h\nh".into();
        log.record(&e);
        let text = std::fs::read_to_string(std::fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap().path()).unwrap();
        assert_eq!(text.lines().filter(|l| !l.starts_with('#')).count(), 1, "{text}");
        assert!(!text.replace("\r\n", "").contains(['\r', '\n']), "a bare line break: {text:?}");
        let got = log.search(&Query::default());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].recipient_status[1], "a;b\\nc'");
        assert_eq!(got[0].client_hostname, "h\\nh");
    }

    #[test]
    fn files_roll_at_the_size_limit_and_old_ones_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let log = Log::new(dir.path()).with_limits(MAX_AGE, 600, MAX_DIRECTORY_SIZE);
        for i in 0..6 {
            log.record(&event(
                "RECEIVE",
                "a@x.test",
                "b@y.test",
                &format!("message number {i} with a longer subject to fill the file"),
            ));
        }
        let n = std::fs::read_dir(dir.path()).unwrap().count();
        assert!(n >= 3, "rolled into several files: {n}");
        assert_eq!(log.search(&Query::default()).len(), 6);
        // Age: everything older than the limit goes when a new file starts.
        let old = Log::new(dir.path()).with_limits(Duration::ZERO, 600, MAX_DIRECTORY_SIZE);
        std::thread::sleep(Duration::from_millis(20));
        old.clean();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
