//! The queue viewer: `Get-Queue`, `Get-Message`, `Retry-Queue`, `Suspend-Message`, `Resume-Message`, `Remove-Message`.
//!
//!
//! The queue lives in `<data dir>/queue/<id>.json` + `<id>.eml` (written by the transport, `ex-smtp`). The commands
//! read those files; the ones that change a message edit its `.json`, which the running transport looks at again
//! on its next scan of the queue (every 30 seconds).

use super::args::Bound;
use super::fmt::{Cell, Obj};
use super::{Ctx, Error, Out};
use crate::transport::{QueueKey, connector, find_best_connector, queue_key};
use ex_store::format_size;
use std::path::{Path, PathBuf};

const QUEUE_VIEW: &[&str] = &[
    "Identity",
    "DeliveryType",
    "Status",
    "MessageCount",
    "Velocity",
    "RiskLevel",
    "OutboundIPPool",
    "NextHopDomain",
];
const MESSAGE_VIEW: &[&str] = &["Identity", "FromAddress", "Status", "Queue", "Subject"];

fn queue_dir(ctx: &Ctx<'_>) -> PathBuf {
    ctx.env.data_dir.join("queue")
}

/// One message of the queue (`<id>.json` of the transport).
struct Msg {
    path: PathBuf,
    raw: serde_json::Value,
    id: String,
    sender: String,
    rcpts: Vec<String>,
    created: i64,
    attempts: u32,
    next_attempt: i64,
    last_error: Option<String>,
    suspended: bool,
    size: u64,
    subject: String,
    message_id: String,
    key: QueueKey,
}

impl Msg {
    fn str(&self, k: &str) -> Option<&str> {
        self.raw.get(k).and_then(|v| v.as_str())
    }

    /// `MessageStatus`: Suspended, Retry (a delivery attempt failed and the next is scheduled) or Ready.
    fn status(&self, now_ms: i64) -> &'static str {
        if self.suspended {
            "Suspended"
        } else if self.attempts > 0 && self.next_attempt > now_ms {
            "Retry"
        } else {
            "Ready"
        }
    }

    /// The row id of the message in a message identity: stable, derived from the transport's message id.
    fn row_id(&self) -> i64 {
        i64::from(
            u32::from_str_radix(self.id.get(..8).unwrap_or("0"), 16).unwrap_or(0) % 1_000_000_000,
        ) + 1
    }

    fn write(&self, raw: &serde_json::Value) -> Result<(), Error> {
        let tmp = self.path.with_extension(format!("{}.tmp", uuid_like()));
        let bytes = serde_json::to_vec(raw).map_err(|e| Error::new(e.to_string()))?;
        std::fs::write(&tmp, bytes)
            .and_then(|()| std::fs::rename(&tmp, &self.path))
            .map_err(|e| {
                Error::new(format!(
                    "The queue entry {} couldn't be updated: {e}",
                    self.id
                ))
            })
    }
}

fn uuid_like() -> String {
    format!(
        "{:x}{:x}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    )
}

/// The `Subject` and `Message-ID` of a message file (the header block only).
fn header_fields(eml: &Path) -> (String, String) {
    use std::io::Read;
    let mut buf = vec![0u8; 16 * 1024];
    let n = std::fs::File::open(eml)
        .and_then(|mut f| f.read(&mut buf))
        .unwrap_or(0);
    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
    let head = text
        .split("\r\n\r\n")
        .next()
        .unwrap_or("")
        .split("\n\n")
        .next()
        .unwrap_or("");
    let mut unfolded: Vec<String> = Vec::new();
    for l in head.lines() {
        if l.starts_with([' ', '\t']) {
            if let Some(last) = unfolded.last_mut() {
                last.push(' ');
                last.push_str(l.trim());
            }
        } else {
            unfolded.push(l.to_owned());
        }
    }
    let find = |name: &str| {
        unfolded
            .iter()
            .find_map(|l| {
                l.split_once(':')
                    .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.trim().to_owned())
            })
            .unwrap_or_default()
    };
    (find("subject"), find("message-id"))
}

async fn load(ctx: &Ctx<'_>) -> Result<Vec<Msg>, Error> {
    let dir = queue_dir(ctx);
    let connectors = connector::load(ctx.store).await?;
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for f in rd.filter_map(Result::ok) {
        let path = f.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(raw) = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        else {
            continue;
        };
        let eml = path.with_extension("eml");
        let size = std::fs::metadata(&eml).map_or(0, |m| m.len());
        let (subject, message_id) = header_fields(&eml);
        let s = |k: &str| raw.get(k).and_then(|v| v.as_str()).unwrap_or("").to_owned();
        let domain = s("domain");
        // An entry the transport has not routed yet: where it would go now.
        let key = raw
            .get("queue")
            .and_then(|q| serde_json::from_value::<QueueKey>(q.clone()).ok())
            .unwrap_or_else(|| {
                let found = find_best_connector(&connectors, &domain, size);
                queue_key(&found, &domain)
            });
        out.push(Msg {
            id: s("id"),
            sender: s("sender"),
            rcpts: raw
                .get("rcpts")
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
            created: raw.get("created").and_then(|v| v.as_i64()).unwrap_or(0),
            attempts: raw.get("attempts").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
            next_attempt: raw
                .get("next_attempt")
                .and_then(|v| v.as_i64())
                .unwrap_or(0),
            last_error: raw
                .get("last_error")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
            suspended: raw
                .get("suspended")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            size,
            subject,
            message_id,
            key,
            path,
            raw,
        });
    }
    out.sort_by(|a, b| a.created.cmp(&b.created).then(a.id.cmp(&b.id)));
    Ok(out)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// How the cmdlets show a date (`12/5/2026 3:04:05 PM`, local time).
fn date(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%-m/%-d/%Y %-I:%M:%S %p")
                .to_string()
        })
        .unwrap_or_default()
}

// ------------------------------------------------------------------------------------------------ queues

/// `QueueIdentity.RowId`: a number that identifies the queue (`DeliveryType`, `NextHopDomain`, connector).
fn queue_row_id(k: &QueueKey) -> i64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in format!(
        "{}|{}|{}",
        k.delivery_type,
        k.next_hop.to_ascii_lowercase(),
        k.connector.as_deref().unwrap_or("")
    )
    .bytes()
    {
        h = (h ^ u64::from(b)).wrapping_mul(0x100000001b3);
    }
    (h % 100_000) as i64 + 1
}

fn queue_identity(ctx: &Ctx<'_>, k: &QueueKey) -> String {
    format!("{}\\{}", server_name(ctx), queue_row_id(k))
}

fn server_name(ctx: &Ctx<'_>) -> String {
    ctx.env
        .hostname
        .split('.')
        .next()
        .unwrap_or(&ctx.env.hostname)
        .to_ascii_uppercase()
}

fn queue_objects(ctx: &Ctx<'_>, msgs: &[Msg]) -> Vec<Obj> {
    let now = now_ms();
    let mut keys: Vec<&QueueKey> = Vec::new();
    for m in msgs {
        if !keys.contains(&&m.key) {
            keys.push(&m.key);
        }
    }
    keys.sort_by(|a, b| {
        (&a.delivery_type, a.next_hop.to_ascii_lowercase())
            .cmp(&(&b.delivery_type, b.next_hop.to_ascii_lowercase()))
    });
    keys.into_iter()
        .map(|k| {
            let inq: Vec<&Msg> = msgs.iter().filter(|m| &m.key == k).collect();
            let retrying: Vec<&&Msg> = inq.iter().filter(|m| m.status(now) == "Retry").collect();
            let status = if retrying.is_empty() {
                "Ready"
            } else {
                "Retry"
            };
            let last_error = inq
                .iter()
                .filter(|m| m.attempts > 0 || m.str("unreachable").is_some())
                .filter_map(|m| m.last_error.as_deref())
                .next_back();
            let next = retrying.iter().map(|m| m.next_attempt).min();
            Obj::new()
                .with("Identity", Cell::text(queue_identity(ctx, k)))
                .with("DeliveryType", Cell::text(&k.delivery_type))
                .with("NextHopDomain", Cell::text(&k.next_hop))
                .with("TlsDomain", Cell::Empty)
                .with(
                    "NextHopConnector",
                    Cell::text("00000000-0000-0000-0000-000000000000"),
                )
                .with("Status", Cell::text(status))
                .with("MessageCount", Cell::Int(inq.len() as i64))
                .with("LastError", Cell::opt(last_error))
                .with(
                    "RetryCount",
                    Cell::Int(inq.iter().map(|m| i64::from(m.attempts)).max().unwrap_or(0)),
                )
                .with("LastRetryTime", Cell::Empty)
                .with("FirstRetryTime", Cell::Empty)
                .with(
                    "NextRetryTime",
                    next.map_or(Cell::Empty, |t| Cell::text(date(t))),
                )
                .with("DeferredMessageCount", Cell::Int(retrying.len() as i64))
                .with("LockedMessageCount", Cell::Int(0))
                .with("IncomingRate", Cell::Int(0))
                .with("OutgoingRate", Cell::Int(0))
                .with("Velocity", Cell::Int(0))
                .with("RiskLevel", Cell::text("Normal"))
                .with("OutboundIPPool", Cell::Int(0))
                .with("NextHopCategory", Cell::text("External"))
        })
        .collect()
}

/// `QueueIdentity` text: `[server\]rowid` or `[server\]next hop domain`; just the server name lists its queues.
fn matches_queue(ctx: &Ctx<'_>, ident: &str, k: &QueueKey) -> bool {
    let rest = match ident.split_once('\\') {
        Some((server, rest))
            if server.eq_ignore_ascii_case(&server_name(ctx))
                || server.eq_ignore_ascii_case(&ctx.env.hostname) =>
        {
            rest
        }
        Some(_) => return false,
        None => ident,
    };
    rest.parse::<i64>()
        .map(|n| n == queue_row_id(k))
        .unwrap_or(false)
        || rest.eq_ignore_ascii_case(&k.next_hop)
}

fn not_found(ident: &str) -> Error {
    Error::new(format!("The object with identity {ident} wasn't found."))
}

// ------------------------------------------------------------------------------------------------ filters

/// `-Filter "Status -eq 'Retry' -and MessageCount -gt 5"`. Only `-and` joins conditions, as in the queue viewer
/// (`QueueViewerStrings.FilterTypeNotSupported`).
fn filter_matches(filter: &str, o: &Obj) -> Result<bool, Error> {
    let bad = |m: &str| {
        Error::new(format!(
            "Cannot bind parameter 'Filter' to the target. Exception setting \"Filter\": \"{m}\""
        ))
    };
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in filter.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => {
                quote = None;
                tokens.push(std::mem::take(&mut cur));
                tokens.push(String::new());
                tokens.pop();
            }
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
                quote = Some(ch);
            }
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    let mut ok = true;
    let mut it = tokens.into_iter().peekable();
    loop {
        let Some(prop) = it.next() else {
            return Err(bad("Invalid filter syntax."));
        };
        let (Some(op), Some(value)) = (it.next(), it.next()) else {
            return Err(bad("Invalid filter syntax."));
        };
        let Some(cell) = o.get(prop.trim_matches('$')) else {
            return Err(Error::new(
                "An invalid field name was used in the expression.",
            ));
        };
        let have = cell.render();
        let num = |s: &str| s.trim().parse::<f64>().ok();
        let cmp = |a: &str, b: &str| match (num(a), num(b)) {
            (Some(x), Some(y)) => x.partial_cmp(&y),
            _ => Some(a.to_lowercase().cmp(&b.to_lowercase())),
        };
        let like = |pat: &str| {
            let (p, h) = (pat.to_lowercase(), have.to_lowercase());
            let parts: Vec<&str> = p.split('*').collect();
            if parts.len() == 1 {
                return h == p;
            }
            let (first, last) = (parts[0], parts[parts.len() - 1]);
            if !h.starts_with(first)
                || !h[first.len()..].ends_with(last)
                || h.len() < first.len() + last.len()
            {
                return false;
            }
            let mut pos = first.len();
            let end = h.len() - last.len();
            for mid in &parts[1..parts.len() - 1] {
                match h[pos..end].find(mid) {
                    Some(i) => pos += i + mid.len(),
                    None => return false,
                }
            }
            true
        };
        let r = match op.to_ascii_lowercase().as_str() {
            "-eq" => cmp(&have, &value) == Some(std::cmp::Ordering::Equal),
            "-ne" => cmp(&have, &value) != Some(std::cmp::Ordering::Equal),
            "-gt" => cmp(&have, &value) == Some(std::cmp::Ordering::Greater),
            "-ge" => matches!(
                cmp(&have, &value),
                Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal)
            ),
            "-lt" => cmp(&have, &value) == Some(std::cmp::Ordering::Less),
            "-le" => matches!(
                cmp(&have, &value),
                Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal)
            ),
            "-like" => like(&value),
            "-notlike" => !like(&value),
            _ => return Err(bad("Invalid filter syntax.")),
        };
        ok &= r;
        match it.next().map(|t| t.to_ascii_lowercase()) {
            None => return Ok(ok),
            Some(t) if t == "-and" => {}
            Some(t) if t == "-or" || t == "-not" => {
                return Err(Error::new(
                    "An unsupported operator was used in the filter. The logical Or (-or) and logical Not (-not) operators are currently not supported.",
                ));
            }
            Some(_) => return Err(bad("Invalid filter syntax.")),
        }
    }
}

pub(crate) async fn get_queue(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let msgs = load(ctx).await?;
    let mut objs = queue_objects(ctx, &msgs);
    if let Some(ident) = b.str("Identity") {
        let keys: Vec<&QueueKey> = msgs
            .iter()
            .map(|m| &m.key)
            .filter(|k| matches_queue(ctx, ident, k))
            .collect();
        let ids: Vec<String> = keys.iter().map(|k| queue_identity(ctx, k)).collect();
        objs.retain(|o| {
            ids.iter()
                .any(|i| o.get("Identity").is_some_and(|c| c.render() == *i))
        });
        if objs.is_empty() {
            return Err(not_found(ident));
        }
    }
    if let Some(f) = b.str("Filter") {
        let mut keep = Vec::new();
        for o in objs {
            if filter_matches(f, &o)? {
                keep.push(o);
            }
        }
        objs = keep;
    }
    if let Some(s) = b.str("Server")
        && !s.eq_ignore_ascii_case(&server_name(ctx))
        && !s.eq_ignore_ascii_case(&ctx.env.hostname)
    {
        return Err(Error::new(format!(
            "The computer \"{s}\" was not found. The values provided for this parameter must be valid fully qualified domain names."
        )));
    }
    Ok(Out::table(objs, QUEUE_VIEW))
}

// ------------------------------------------------------------------------------------------------ messages

fn message_identity(ctx: &Ctx<'_>, m: &Msg) -> String {
    format!(
        "{}\\{}\\{}",
        server_name(ctx),
        queue_row_id(&m.key),
        m.row_id()
    )
}

fn message_objects(ctx: &Ctx<'_>, msgs: &[&Msg], recipients: bool) -> Vec<Obj> {
    let now = now_ms();
    msgs.iter()
        .map(|m| {
            let mut o = Obj::new()
                .with("Identity", Cell::text(message_identity(ctx, m)))
                .with("InternetMessageId", Cell::text(&m.message_id))
                .with("FromAddress", Cell::text(&m.sender))
                .with("Status", Cell::text(m.status(now)))
                .with("Size", Cell::text(format_size(m.size)))
                .with("MessageSourceName", Cell::text("SMTP"))
                .with("SourceIP", Cell::Empty)
                .with("SCL", Cell::Int(0))
                .with("DateReceived", Cell::text(date(m.created * 1000)))
                .with(
                    "ExpirationTime",
                    Cell::text(date((m.created + 2 * 24 * 3600) * 1000)),
                )
                .with("LastError", Cell::opt(m.last_error.as_deref()))
                .with("RetryCount", Cell::Int(i64::from(m.attempts)))
                .with("Queue", Cell::text(queue_identity(ctx, &m.key)))
                .with("Subject", Cell::text(&m.subject));
            if recipients {
                o = o.with(
                    "Recipients",
                    Cell::multi(m.rcpts.iter().map(|r| format!("[{r}] Ready"))),
                );
            }
            o
        })
        .collect()
}

/// `MessageIdentity`: `[server\]queue\message`, or just the message row id.
fn matches_message(ctx: &Ctx<'_>, ident: &str, m: &Msg) -> bool {
    let parts: Vec<&str> = ident.split('\\').collect();
    let (server_ok, rest) = match parts.len() {
        3 => (
            parts[0].eq_ignore_ascii_case(&server_name(ctx))
                || parts[0].eq_ignore_ascii_case(&ctx.env.hostname),
            &parts[1..],
        ),
        _ => (true, &parts[..]),
    };
    server_ok
        && match rest {
            [q, msg] => {
                q.parse::<i64>()
                    .map(|n| n == queue_row_id(&m.key))
                    .unwrap_or(false)
                    && msg.parse::<i64>().map(|n| n == m.row_id()).unwrap_or(false)
            }
            [msg] => {
                msg.parse::<i64>().map(|n| n == m.row_id()).unwrap_or(false)
                    || msg.eq_ignore_ascii_case(&m.message_id)
            }
            _ => false,
        }
}

pub(crate) async fn get_message(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    let msgs = load(ctx).await?;
    let mut sel: Vec<&Msg> = msgs.iter().collect();
    if let Some(ident) = b.str("Identity") {
        sel.retain(|m| matches_message(ctx, ident, m));
        if sel.is_empty() {
            return Err(not_found(ident));
        }
    }
    if let Some(q) = b.str("Queue") {
        sel.retain(|m| matches_queue(ctx, q, &m.key));
        if sel.is_empty() && !msgs.iter().any(|m| matches_queue(ctx, q, &m.key)) {
            return Err(not_found(q));
        }
    }
    let mut objs = message_objects(ctx, &sel, b.switch("IncludeRecipientInfo"));
    if let Some(f) = b.str("Filter") {
        let mut keep = Vec::new();
        for o in objs {
            if filter_matches(f, &o)? {
                keep.push(o);
            }
        }
        objs = keep;
    }
    Ok(Out::table(objs, MESSAGE_VIEW))
}

// ------------------------------------------------------------------------------------------------ actions

/// The messages a `Retry-Queue` / `Suspend-Message` ... targets: the identity or the filter (one of them is required).
fn need_target(b: &Bound) -> Result<(), Error> {
    if b.str("Identity").is_none() && b.str("Filter").is_none() {
        return Err(Error::new(
            "You must specify either an identity or a filter for this operation.",
        ));
    }
    Ok(())
}

pub(crate) async fn retry_queue(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    need_target(&b)?;
    let msgs = load(ctx).await?;
    let queues = queue_objects(ctx, &msgs);
    let mut ids: Vec<String> = Vec::new();
    for o in &queues {
        let id = o.get("Identity").map(Cell::render).unwrap_or_default();
        let hit = match (b.str("Identity"), b.str("Filter")) {
            (Some(i), _) => msgs
                .iter()
                .any(|m| matches_queue(ctx, i, &m.key) && queue_identity(ctx, &m.key) == id),
            (None, Some(f)) => filter_matches(f, o)?,
            _ => false,
        };
        if hit {
            ids.push(id);
        }
    }
    if ids.is_empty() && b.str("Identity").is_some() {
        return Err(not_found(b.str("Identity").unwrap_or_default()));
    }
    // `RetryQueue`: connect again at once; the transport tries the messages at its next scan.
    for m in msgs
        .iter()
        .filter(|m| ids.contains(&queue_identity(ctx, &m.key)) && !m.suspended)
    {
        let mut raw = m.raw.clone();
        raw["next_attempt"] = 0.into();
        m.write(&raw)?;
    }
    Ok(Out::none())
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Suspend,
    Resume,
    Remove { ndr: bool },
}

async fn message_action(ctx: &mut Ctx<'_>, b: Bound, action: Action) -> Result<Out, Error> {
    need_target(&b)?;
    let msgs = load(ctx).await?;
    let all: Vec<&Msg> = msgs.iter().collect();
    let objs = message_objects(ctx, &all, false);
    let mut hits: Vec<&Msg> = Vec::new();
    for (m, o) in all.iter().zip(&objs) {
        let hit = match (b.str("Identity"), b.str("Filter")) {
            (Some(i), _) => matches_message(ctx, i, m),
            (None, Some(f)) => filter_matches(f, o)?,
            _ => false,
        };
        if hit {
            hits.push(m);
        }
    }
    if let Some(i) = b.str("Identity")
        && hits.is_empty()
    {
        return Err(not_found(i));
    }
    for m in hits {
        let mut raw = m.raw.clone();
        match action {
            Action::Suspend => raw["suspended"] = true.into(),
            Action::Resume => {
                if !m.suspended {
                    return Err(Error::new(format!(
                        "The operation wasn't performed on the message with identity {}. You must suspend the message first.",
                        message_identity(ctx, m)
                    )));
                }
                raw["suspended"] = false.into();
                raw["next_attempt"] = 0.into();
            }
            // Without an NDR the message just goes; with one the transport reports it to the sender.
            Action::Remove { ndr: false } => {
                let _ = std::fs::remove_file(&m.path);
                let _ = std::fs::remove_file(m.path.with_extension("eml"));
                continue;
            }
            Action::Remove { ndr: true } => {
                raw["remove_with_ndr"] = true.into();
                raw["suspended"] = false.into();
                raw["next_attempt"] = 0.into();
            }
        }
        m.write(&raw)?;
    }
    Ok(Out::none())
}

pub(crate) async fn suspend_message(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    message_action(ctx, b, Action::Suspend).await
}

pub(crate) async fn resume_message(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    message_action(ctx, b, Action::Resume).await
}

pub(crate) async fn remove_message(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    // `RemoveMessage.WithNDR` defaults to $true.
    let ndr = b.bool("WithNDR").unwrap_or(true);
    message_action(ctx, b, Action::Remove { ndr }).await
}

// ------------------------------------------------------------------------------------------------ tracking

/// A date as an administrator types it (`2026-12-05`, `2026-12-05 14:30`, `12/5/2026 2:30 PM`, ISO 8601), local time.
fn parse_date(param: &str, text: &str) -> Result<chrono::DateTime<chrono::Utc>, Error> {
    use chrono::{Local, NaiveDate, NaiveDateTime, TimeZone};
    let t = text.trim();
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(t) {
        return Ok(d.with_timezone(&chrono::Utc));
    }
    let naive = [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M:%S",
        "%m/%d/%Y %I:%M:%S %p",
        "%m/%d/%Y %I:%M %p",
        "%m/%d/%Y %H:%M:%S",
        "%m/%d/%Y %H:%M",
    ]
    .iter()
    .find_map(|f| NaiveDateTime::parse_from_str(t, f).ok())
    .or_else(|| {
        ["%Y-%m-%d", "%m/%d/%Y"]
            .iter()
            .find_map(|f| NaiveDate::parse_from_str(t, f).ok())
            .and_then(|d| d.and_hms_opt(0, 0, 0))
    });
    naive
        .and_then(|n| Local.from_local_datetime(&n).earliest())
        .map(|d| d.with_timezone(&chrono::Utc))
        .ok_or_else(|| Error::new(format!("Cannot process argument transformation on parameter '{param}'. Cannot convert value \"{text}\" to type \"System.DateTime\". Error: \"String was not recognized as a valid DateTime.\"")))
}

/// `Get-MessageTrackingLog`: the events of the tracking log that match every given condition, oldest first.
pub(crate) async fn get_message_tracking_log(ctx: &mut Ctx<'_>, b: Bound) -> Result<Out, Error> {
    use crate::transport::tracking::{Log, Query};
    if let Some(s) = b.str("Server")
        && !s.eq_ignore_ascii_case(&server_name(ctx))
        && !s.eq_ignore_ascii_case(&ctx.env.hostname)
    {
        return Err(Error::new(format!(
            "The computer \"{s}\" was not found. The values provided for this parameter must be valid fully qualified domain names."
        )));
    }
    let own = |k: &str| b.str(k).map(str::to_owned);
    let q = Query {
        start: b.str("Start").map(|v| parse_date("Start", v)).transpose()?,
        end: b.str("End").map(|v| parse_date("End", v)).transpose()?,
        event_id: own("EventId"),
        source: own("Source"),
        sender: own("Sender"),
        recipients: b.list("Recipients"),
        message_id: own("MessageId"),
        internal_message_id: own("InternalMessageId"),
        network_message_id: own("NetworkMessageId"),
        subject: own("MessageSubject"),
        reference: own("Reference"),
    };
    let mut events = Log::new(Log::default_dir(&ctx.env.data_dir)).search(&q);
    let limit = match b.int("ResultSize") {
        Some(n) if n >= 0 => n as usize,
        Some(_) => usize::MAX,
        None => 1000,
    };
    events.truncate(limit);
    let objs = events
        .into_iter()
        .map(|e| {
            let n = |v: Option<i64>| v.map_or(Cell::Empty, Cell::Int);
            Obj::new()
                .with(
                    "Timestamp",
                    Cell::text(
                        e.timestamp
                            .with_timezone(&chrono::Local)
                            .format("%-m/%-d/%Y %-I:%M:%S %p")
                            .to_string(),
                    ),
                )
                .with("ClientIp", Cell::text(&e.client_ip))
                .with("ClientHostname", Cell::text(&e.client_hostname))
                .with("ServerIp", Cell::text(&e.server_ip))
                .with("ServerHostname", Cell::text(&e.server_hostname))
                .with("SourceContext", Cell::text(&e.source_context))
                .with("ConnectorId", Cell::text(&e.connector_id))
                .with("Source", Cell::text(&e.source))
                .with("EventId", Cell::text(&e.event_id))
                .with("InternalMessageId", Cell::text(&e.internal_message_id))
                .with("MessageId", Cell::text(&e.message_id))
                .with("NetworkMessageId", Cell::text(&e.network_message_id))
                .with("Recipients", Cell::multi(e.recipients.clone()))
                .with("RecipientStatus", Cell::multi(e.recipient_status.clone()))
                .with("TotalBytes", n(e.total_bytes))
                .with("RecipientCount", n(e.recipient_count))
                .with(
                    "RelatedRecipientAddress",
                    Cell::text(&e.related_recipient_address),
                )
                .with("Reference", Cell::multi(e.reference.clone()))
                .with("MessageSubject", Cell::text(&e.message_subject))
                .with("Sender", Cell::text(&e.sender))
                .with("ReturnPath", Cell::text(&e.return_path))
                .with("Directionality", Cell::text(&e.directionality))
                .with("TenantId", Cell::text(&e.tenant_id))
                .with("OriginalClientIp", Cell::text(&e.original_client_ip))
                .with("OriginalServerIp", Cell::text(&e.original_server_ip))
                .with("CustomData", Cell::text(&e.custom_data))
        })
        .collect();
    Ok(Out::table(
        objs,
        &[
            "Timestamp",
            "Source",
            "EventId",
            "Sender",
            "Recipients",
            "MessageSubject",
        ],
    ))
}
