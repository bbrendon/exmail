//! Durable outbound queue and the SMTP client that drains it.
//!
//! Layout under `<data_dir>/queue/`: `<id>.eml` (the message) and `<id>.json` (the envelope). Both are
//! written to a temp file, fsynced and renamed; the `.json` is renamed last, so an entry exists only once
//! its message is complete. Orphaned `.eml`/`.tmp` files are swept at startup.

use crate::{dsn::{self, DsnRcpt, Envelope, Kind, RcptDsn, Report, Ret}, BoxIo, Io, delivery};
use ex_directory::transport::{AuthMechanism, QueueKey, Route, SendConnector, connector as send_connectors, find_best_connector, queue_key};
use ex_directory::transport::protocollog::LogSession;
use ex_http::AppState;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::{Notify, Semaphore},
    time::timeout,
};
use tokio_rustls::rustls;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub sender: String,
    pub account_id: Option<i64>,
    pub domain: String,
    pub rcpts: Vec<String>,
    pub created: i64,
    pub attempts: u32,
    /// Unix milliseconds.
    pub next_attempt: i64,
    pub last_error: Option<String>,
    /// RET / ENVID / arrival of the message, for reports.
    #[serde(default)]
    pub env: Envelope,
    /// NOTIFY / ORCPT per recipient address.
    #[serde(default)]
    pub dsn: Vec<(String, RcptDsn)>,
    /// The delay report was sent (once per message).
    #[serde(default)]
    pub delay_sent: bool,
    /// The queue the message waits in (`NextHopSolutionKey`), updated at every routing decision. `None` for an
    /// entry written before connectors existed.
    #[serde(default)]
    pub queue: Option<QueueKey>,
    /// Held by `Suspend-Message` (`MessageStatus.Suspended`): not delivered until `Resume-Message`.
    #[serde(default)]
    pub suspended: bool,
    /// Why no connector routes the message (`RoutedMailItem.UnreachableReasons`), while it is unreachable.
    #[serde(default)]
    pub unreachable: Option<String>,
    /// The ids of the message in the tracking log (`internal-message-id`, `network-message-id`).
    #[serde(default)]
    pub internal_id: i64,
    #[serde(default)]
    pub network_id: String,
    /// Set by `Remove-Message -WithNDR $true`: the message is failed with an NDR at the next scan
    /// (`SmtpResponse.MessageDeletedByAdministrativeAction`).
    #[serde(default)]
    pub remove_with_ndr: bool,
    /// The message originates here (`delivery::originates`), so it may get the DKIM signature of its From domain when it
    /// is transmitted. An entry written before signing existed does not say so and stays unsigned.
    #[serde(default)]
    pub originates: bool,
}

impl Entry {
    fn request(&self, addr: &str) -> RcptDsn {
        delivery::request_for(&self.dsn, addr).cloned().unwrap_or_default()
    }
}

fn wake() -> &'static Notify {
    static N: OnceLock<Notify> = OnceLock::new();
    N.get_or_init(Notify::new)
}

pub fn queue_dir(state: &AppState) -> PathBuf {
    state.config.data_dir.join("queue")
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

async fn write_atomic(dir: &Path, name: &str, data: &[u8]) -> std::io::Result<()> {
    let tmp = dir.join(format!("{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut f = tokio::fs::File::create(&tmp).await?;
    f.write_all(data).await?;
    f.sync_all().await?;
    drop(f);
    tokio::fs::rename(&tmp, dir.join(name)).await?;
    if let Ok(d) = tokio::fs::File::open(dir).await {
        let _ = d.sync_all().await;
    }
    Ok(())
}

/// Persists a message for one destination domain.
#[cfg(test)]
pub async fn enqueue(
    state: &AppState,
    sender: &str,
    account_id: Option<i64>,
    domain: &str,
    rcpts: Vec<String>,
    raw: &[u8],
) -> std::io::Result<()> {
    enqueue_dsn(state, sender, account_id, domain, rcpts, raw, &Envelope::new(Ret::Default, None, &state.config.hostname), &[], false).await
}

/// [`enqueue`] with the DSN request of the message and its recipients, and whether the message originates here. A message
/// without reports ([`Envelope::no_reports`]) is queued with `NOTIFY=NEVER` for every recipient: that outlives a restart, and the
/// next server is asked for the same.
#[allow(clippy::too_many_arguments)]
pub async fn enqueue_dsn(
    state: &AppState,
    sender: &str,
    account_id: Option<i64>,
    domain: &str,
    rcpts: Vec<String>,
    raw: &[u8],
    env: &Envelope,
    requests: &[(String, RcptDsn)],
    originates: bool,
) -> std::io::Result<()> {
    let dir = queue_dir(state);
    tokio::fs::create_dir_all(&dir).await?;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let entry_rcpts = rcpts.clone();
    let ids = crate::track::current(raw);
    let entry = Entry {
        id: id.clone(),
        sender: sender.to_owned(),
        account_id,
        domain: domain.to_owned(),
        rcpts,
        created: now(),
        attempts: 0,
        next_attempt: 0,
        last_error: None,
        dsn: if env.no_reports { never(&entry_rcpts, requests) } else { rcpts_requests(&entry_rcpts, requests) },
        env: env.clone(),
        delay_sent: false,
        queue: None,
        suspended: false,
        unreachable: None,
        internal_id: ids.internal,
        network_id: ids.network,
        remove_with_ndr: false,
        originates,
    };
    write_atomic(&dir, &format!("{id}.eml"), raw).await?;
    write_atomic(&dir, &format!("{id}.json"), &serde_json::to_vec(&entry)?).await?;
    wake().notify_waiters();
    wake().notify_one();
    Ok(())
}

fn never(rcpts: &[String], requests: &[(String, RcptDsn)]) -> Vec<(String, RcptDsn)> {
    let orcpt = |r: &str| delivery::request_for(requests, r).and_then(|d| d.orcpt.clone());
    rcpts.iter().map(|r| (r.clone(), RcptDsn { notify: dsn::Notify(dsn::Notify::NEVER), orcpt: orcpt(r) })).collect()
}

fn rcpts_requests(rcpts: &[String], requests: &[(String, RcptDsn)]) -> Vec<(String, RcptDsn)> {
    rcpts.iter().filter_map(|r| delivery::request_for(requests, r).map(|d| (r.clone(), d.clone()))).filter(|(_, d)| *d != RcptDsn::default()).collect()
}

// ------------------------------------------------------------------------------------------ routing

/// Where to deliver a domain's mail.
#[derive(Clone)]
pub enum Router {
    /// DNS MX lookup with A/AAAA fallback, port 25.
    System(Arc<hickory_resolver::TokioResolver>),
    /// Fixed destinations (tests, smarthost setups). Domains not listed fail permanently.
    Static(HashMap<String, SocketAddr>),
}

#[derive(Debug)]
pub enum RouteError {
    Temp(String),
    Perm(String),
}

#[derive(Debug, Clone)]
pub struct Target {
    pub host: String,
    pub addrs: Vec<SocketAddr>,
}

impl Router {
    pub fn system() -> anyhow::Result<Self> {
        Ok(Router::System(Arc::new(hickory_resolver::Resolver::builder_tokio()?.build()?)))
    }

    /// Like [`Router::system`], but with the external DNS servers of the `[dns]` section when it lists any.
    pub fn for_config(config: &ex_core::Config) -> anyhow::Result<Self> {
        if config.dns.servers().is_empty() {
            return Self::system();
        }
        Ok(Router::System(crate::dns::resolver(&config.dns).map_err(anyhow::Error::msg)?))
    }

    pub async fn resolve(&self, domain: &str) -> Result<Vec<Target>, RouteError> {
        self.resolve_port(domain, 25).await
    }

    /// The addresses of the smart hosts of a connector, in the order of the connector (`ConnectorDeliveryHop`
    /// load balances over them; the first reachable one is used here). `[1.2.3.4]` is an address, anything else a
    /// host name.
    pub async fn smart_host_targets(&self, hosts: &[String], port: u16) -> Result<Vec<Target>, RouteError> {
        let mut out = Vec::new();
        for h in hosts {
            if let Some(ip) = h.strip_prefix('[').and_then(|x| x.strip_suffix(']')).and_then(|x| x.parse::<std::net::IpAddr>().ok()) {
                out.push(Target { host: h.clone(), addrs: vec![SocketAddr::new(ip, port)] });
                continue;
            }
            let Router::System(r) = self else { continue };
            if let Ok(ips) = r.lookup_ip(format!("{h}.").as_str()).await {
                let addrs: Vec<SocketAddr> = ips.iter().map(|ip| SocketAddr::new(ip, port)).collect();
                if !addrs.is_empty() {
                    out.push(Target { host: h.clone(), addrs });
                }
            }
        }
        if out.is_empty() {
            return Err(RouteError::Temp(format!("4.4.4 No smart host of the Send connector can be resolved ({})", hosts.join(";"))));
        }
        Ok(out)
    }

    async fn resolve_port(&self, domain: &str, port: u16) -> Result<Vec<Target>, RouteError> {
        match self {
            Router::Static(map) => match map.get(&domain.to_ascii_lowercase()) {
                Some(a) => Ok(vec![Target { host: "localhost".into(), addrs: vec![*a] }]),
                None => Err(RouteError::Perm(format!("5.4.4 No route to domain {domain}"))),
            },
            Router::System(r) => {
                use hickory_resolver::proto::rr::RData;
                let name = format!("{}.", domain.trim_end_matches('.'));
                let mut mx: Vec<(u16, String)> = Vec::new();
                match r.mx_lookup(name.as_str()).await {
                    Ok(l) => {
                        for rec in l.answers() {
                            if let RData::MX(m) = &rec.data {
                                mx.push((m.preference, m.exchange.to_utf8().trim_end_matches('.').to_owned()));
                            }
                        }
                    }
                    Err(e) if e.is_nx_domain() => {
                        return Err(RouteError::Perm(format!("5.1.2 Domain {domain} not found (DNS NXDOMAIN)")));
                    }
                    Err(e) if e.is_no_records_found() => {}
                    Err(e) => return Err(RouteError::Temp(format!("4.4.3 DNS MX lookup failed: {e}"))),
                }
                if mx.len() == 1 && mx[0].1.is_empty() {
                    return Err(RouteError::Perm("5.1.10 Domain does not accept mail (null MX)".into()));
                }
                mx.retain(|(_, h)| !h.is_empty());
                if mx.is_empty() {
                    mx.push((0, domain.to_owned())); // implicit MX (RFC 5321 5.1)
                }
                mx.sort();
                let mut out = Vec::new();
                for (_, host) in mx.into_iter().take(8) {
                    let ips = match r.lookup_ip(format!("{host}.").as_str()).await {
                        Ok(ips) => ips.iter().collect::<Vec<_>>(),
                        Err(_) => continue,
                    };
                    let addrs: Vec<SocketAddr> = ips.into_iter().map(|ip| SocketAddr::new(ip, port)).collect();
                    if !addrs.is_empty() {
                        out.push(Target { host, addrs });
                    }
                }
                if out.is_empty() {
                    return Err(RouteError::Temp(format!("4.4.4 No reachable mail exchanger for {domain}")));
                }
                Ok(out)
            }
        }
    }
}

// ------------------------------------------------------------------------------------------ worker

#[derive(Clone)]
pub struct QueueOptions {
    pub router: Router,
    /// How often the directory is scanned (enqueue also wakes the worker).
    pub poll_interval: Duration,
    /// Give up (and send an NDR) after this long.
    pub max_age: Duration,
    /// Send the delay report after this long (Exchange `DelayNotificationTimeout`).
    pub delay_after: Duration,
    /// Delay before retry n (last value repeats).
    pub backoff: Vec<Duration>,
    /// Concurrent deliveries.
    pub concurrency: usize,
}

impl QueueOptions {
    pub fn new(router: Router) -> Self {
        let m = |s| Duration::from_secs(s);
        Self {
            router,
            poll_interval: m(30),
            max_age: m(2 * 24 * 3600),
            delay_after: m(dsn::DELAY_NOTIFICATION_TIMEOUT_SECS as u64),
            backoff: vec![m(60), m(60), m(60), m(60), m(300), m(900), m(1800), m(3600), m(7200), m(14400)],
            concurrency: 16,
        }
    }
}

/// Runs the queue with the system resolver.
pub async fn run(state: AppState) -> anyhow::Result<()> {
    let router = Router::for_config(&state.config)?;
    run_with(state, QueueOptions::new(router)).await
}

pub async fn run_with(state: AppState, opts: QueueOptions) -> anyhow::Result<()> {
    let dir = queue_dir(&state);
    tokio::fs::create_dir_all(&dir).await?;
    sweep(&dir).await;
    // Read receipts for messages that become read (any protocol); lives as long as the queue.
    tokio::spawn(crate::receipts::watch(state.clone()));
    // Messages with a deferred send time (Schedule send) go out when it has come.
    tokio::spawn(crate::deferred::run(state.clone()));
    let sem = Arc::new(Semaphore::new(opts.concurrency.max(1)));
    let busy: Arc<Mutex<HashSet<String>>> = Arc::default();
    let opts = Arc::new(opts);
    loop {
        let mut rd = tokio::fs::read_dir(&dir).await?;
        while let Some(f) = rd.next_entry().await? {
            let path = f.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else { continue };
            let entry: Entry = match tokio::fs::read(&path).await.ok().and_then(|b| serde_json::from_slice(&b).ok()) {
                Some(e) => e,
                None => {
                    tracing::warn!(file = %path.display(), "unreadable queue entry");
                    continue;
                }
            };
            if entry.suspended || entry.next_attempt > now_ms() || !busy.lock().unwrap().insert(id.clone()) {
                continue;
            }
            let permit = sem.clone().acquire_owned().await?;
            let (state, opts, busy) = (state.clone(), opts.clone(), busy.clone());
            tokio::spawn(async move {
                if let Err(e) = process(&state, &opts, entry).await {
                    tracing::error!(error = %e, "queue processing failed");
                }
                busy.lock().unwrap().remove(&id);
                drop(permit);
            });
        }
        let _ = timeout(opts.poll_interval, wake().notified()).await;
    }
}

async fn sweep(dir: &Path) {
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else { return };
    while let Ok(Some(f)) = rd.next_entry().await {
        let p = f.path();
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
        let orphan = match ext {
            "tmp" => true,
            "eml" => !p.with_extension("json").exists(),
            _ => false,
        };
        if orphan {
            let _ = tokio::fs::remove_file(&p).await;
        }
    }
}

#[derive(Debug, Clone)]
enum Res {
    Done,
    /// Accepted by a server without the DSN extension although the sender asked for a success report: this server
    /// reports it (carries the remote's reply).
    Relayed(String),
    Temp(String),
    Perm(String),
    /// No Send connector routes the recipient's domain: the message waits in the Unreachable queue until the
    /// configuration changes or it expires.
    Unreachable(String),
}

async fn process(state: &AppState, opts: &QueueOptions, entry: Entry) -> anyhow::Result<()> {
    let dir = queue_dir(state);
    let eml = dir.join(format!("{}.eml", entry.id));
    let json = dir.join(format!("{}.json", entry.id));
    let data = match tokio::fs::read(&eml).await {
        Ok(d) => d,
        Err(e) => {
            tracing::error!(id = %entry.id, error = %e, "queue message missing; dropping entry");
            let _ = tokio::fs::remove_file(&json).await;
            return Ok(());
        }
    };
    let mut entry = entry;
    if entry.remove_with_ndr {
        let why = "550 4.3.2 QUEUE.Admin; message deleted by administrative action".to_owned();
        let results: Vec<(String, Res)> = entry.rcpts.iter().map(|r| (r.clone(), Res::Perm(why.clone()))).collect();
        track_results(state, &entry, &data, "", "", &results);
        return finish(state, opts, entry, &data, results).await;
    }
    let a = attempt(state, opts, &entry, &data).await;
    entry.queue = Some(a.queue);

    finish(state, opts, entry, &data, a.results).await
}

/// Records the outcome of one delivery attempt: removes the entry, or reschedules the recipients still
/// pending, and reports permanent failures to the sender.
async fn finish(state: &AppState, opts: &QueueOptions, mut entry: Entry, data: &[u8], results: Vec<(String, Res)>) -> anyhow::Result<()> {
    let dir = queue_dir(state);
    let eml = dir.join(format!("{}.eml", entry.id));
    let json = dir.join(format!("{}.json", entry.id));
    let expired = now() - entry.created >= opts.max_age.as_secs() as i64;
    let mut failed: Vec<(String, String)> = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let mut relayed: Vec<DsnRcpt> = Vec::new();
    let mut unreachable: Option<String> = None;
    for (rcpt, res) in results {
        match res {
            Res::Done => {}
            Res::Relayed(text) => relayed.push(DsnRcpt::new(&rcpt, entry.request(&rcpt).orcpt, &text)),
            Res::Perm(why) => failed.push((rcpt, why)),
            Res::Unreachable(why) if expired => {
                track_results(state, &entry, data, "", "", &[(rcpt.clone(), Res::Perm(format!("4.4.7 QUEUE.Expired; {why}")))]);
                failed.push((rcpt, format!("4.4.7 QUEUE.Expired; message expired in unreachable destination queue. Reason: {why}")))
            }
            Res::Unreachable(why) => {
                unreachable = Some(why);
                pending.push(rcpt);
            }
            Res::Temp(why) if expired => {
                track_results(state, &entry, data, "", "", &[(rcpt.clone(), Res::Perm(format!("4.4.7 Message expired after retrying: {why}")))]);
                failed.push((rcpt, format!("4.4.7 Message expired after retrying: {why}")))
            }
            Res::Temp(why) => {
                entry.last_error = Some(why);
                pending.push(rcpt);
            }
        }
    }
    if !relayed.is_empty() && !entry.sender.is_empty() {
        let report = Report { kind: Kind::Relayed, to: &entry.sender, env: &entry.env, rcpts: &relayed, original: data, remote_mta: None, expiry: None };
        dsn::send(state, entry.account_id, &report).await;
    }
    if !failed.is_empty() {
        send_ndr(state, &entry, &failed, data).await;
    }
    // Delay report: once, when the message is still undelivered after the delay notification timeout, to the
    // recipients that did not turn delay reports off.
    if !pending.is_empty() && !entry.delay_sent && now() - entry.created >= opts.delay_after.as_secs() as i64 {
        entry.delay_sent = true;
        let list: Vec<DsnRcpt> = pending
            .iter()
            .filter(|r| entry.request(r).notify.wants_delay())
            .map(|r| {
                let mut c = DsnRcpt::new(r, entry.request(r).orcpt, "400 4.4.7 Message delayed");
                c.retry_count = entry.attempts;
                c.last_transient = entry.last_error.as_deref().map(|why| format!("Server returned '{why}'")).unwrap_or_default();
                c
            })
            .collect();
        if !list.is_empty() && !(entry.sender.is_empty() && entry.account_id.is_none()) {
            let expiry = entry.created + opts.max_age.as_secs() as i64;
            let report = Report { kind: Kind::Delayed, to: &entry.sender, env: &entry.env, rcpts: &list, original: data, remote_mta: None, expiry: Some(expiry) };
            dsn::send(state, entry.account_id, &report).await;
        }
    }
    if pending.is_empty() {
        let _ = tokio::fs::remove_file(&json).await;
        let _ = tokio::fs::remove_file(&eml).await;
    } else {
        entry.rcpts = pending;
        entry.unreachable = unreachable.clone();
        if let Some(why) = unreachable {
            // Not a delivery failure: nothing was tried. The routing is looked at again at every scan of the
            // queue, which is what `UnreachableMessageQueue.RoutingTablesChangedHandler` (resubmit on a
            // configuration change) amounts to.
            entry.next_attempt = 0;
            entry.last_error = Some(why);
            tracing::info!(id = %entry.id, domain = %entry.domain, err = ?entry.last_error, "message waits in the Unreachable queue");
        } else {
            let n = entry.attempts as usize;
            let delay = opts.backoff.get(n).or(opts.backoff.last()).copied().unwrap_or(Duration::from_secs(60));
            entry.attempts += 1;
            entry.next_attempt = now_ms() + delay.as_millis() as i64;
            tracing::info!(id = %entry.id, domain = %entry.domain, attempts = entry.attempts, err = ?entry.last_error, "delivery deferred");
        }
        write_atomic(&dir, &format!("{}.json", entry.id), &serde_json::to_vec(&entry)?).await?;
    }
    Ok(())
}

/// What one routing and delivery attempt found.
struct Attempt {
    results: Vec<(String, Res)>,
    queue: QueueKey,
}

/// The reason an unrouted message waits.
const NO_MATCHING_CONNECTOR: &str = "A matching connector cannot be found to route the external recipient";

/// The queue of a domain for a router without connectors (fixed destinations).
fn static_queue(domain: &str) -> QueueKey {
    QueueKey { delivery_type: "DnsConnectorDelivery".into(), next_hop: domain.to_ascii_lowercase(), connector: None }
}

/// Picks the Send connector for the message and resolves where to send it.
async fn route(state: &AppState, opts: &QueueOptions, e: &Entry, size: u64) -> Result<(Vec<Target>, Option<SendConnector>, QueueKey), (Res, QueueKey)> {
    let rcpt_err = |r: RouteError, q: QueueKey| match r {
        RouteError::Temp(w) => {
            tracing::info!(id = %e.id, domain = %e.domain, reason = %w, "no route to domain (will retry)");
            (Res::Temp(w), q)
        }
        RouteError::Perm(w) => {
            tracing::info!(id = %e.id, domain = %e.domain, reason = %w, "no route to domain");
            (Res::Perm(w), q)
        }
    };
    if let Router::Static(_) = opts.router {
        let q = static_queue(&e.domain);
        return match opts.router.resolve(&e.domain).await {
            Ok(t) => Ok((t, None, q)),
            Err(r) => Err(rcpt_err(r, q)),
        };
    }
    let connectors = match send_connectors::load(&state.store).await {
        Ok(c) => c,
        Err(er) => return Err((Res::Temp(format!("4.4.0 The Send connectors cannot be read: {er}")), static_queue(&e.domain))),
    };
    let found = find_best_connector(&connectors, &e.domain, size);
    let key = queue_key(&found, &e.domain);
    match found {
        Route::Connector(c, _) => {
            let targets = if c.dns_routing_enabled {
                opts.router.resolve_port(&e.domain, c.port).await
            } else {
                opts.router.smart_host_targets(&c.smart_hosts, c.port).await
            };
            match targets {
                Ok(t) => Ok((t, Some(c.clone()), key)),
                Err(r) => Err(rcpt_err(r, key)),
            }
        }
        Route::NoMatch => {
            tracing::info!(id = %e.id, domain = %e.domain, "no Send connector matches the domain; the message waits in the Unreachable queue");
            Err((Res::Unreachable(NO_MATCHING_CONNECTOR.into()), key))
        }
        Route::TooLarge => {
            tracing::info!(id = %e.id, domain = %e.domain, size, "message is larger than the MaxMessageSize of the Send connectors for the domain");
            Err((Res::Perm("5.3.4 ROUTING.SizeLimit; message size exceeds fixed maximum size for route".into()), key))
        }
        Route::Invalid => Err((Res::Perm("5.1.2 ROUTING.InvalidAddress; invalid address domain".into()), key)),
    }
}

async fn attempt(state: &AppState, opts: &QueueOptions, e: &Entry, data: &[u8]) -> Attempt {
    let all = |r: Res| e.rcpts.iter().map(|a| (a.clone(), r.clone())).collect::<Vec<_>>();
    let (targets, conn, queue) = match route(state, opts, e, data.len() as u64).await {
        Ok(t) => t,
        Err((res, queue)) => {
            let results = all(res);
            track_results(state, e, data, "", queue.connector.as_deref().unwrap_or(""), &results);
            return Attempt { results, queue };
        }
    };
    let connector = queue.connector.clone().unwrap_or_default();
    let mut last = String::from("4.4.1 No host accepted the connection");
    // Signed for the transmission only: reports, tracking and the queue keep the message as it was accepted.
    let wire = crate::dkim::outgoing(&state.store, e.originates, data).await;
    for t in targets {
        for addr in &t.addrs {
            match deliver_to(state, *addr, &t.host, e, &wire, conn.as_ref()).await {
                Ok(res) => {
                    // Exchange records each hand-off in the message tracking log (SEND / FAIL events).
                    for (rcpt, r) in &res {
                        match r {
                            Res::Done | Res::Relayed(_) => tracing::info!(id = %e.id, %rcpt, host = %t.host, %addr, "delivered to remote server"),
                            Res::Temp(why) => tracing::info!(id = %e.id, %rcpt, host = %t.host, %addr, reply = %why, "remote server deferred recipient"),
                            Res::Perm(why) | Res::Unreachable(why) => tracing::info!(id = %e.id, %rcpt, host = %t.host, %addr, reply = %why, "remote server refused recipient"),
                        }
                    }
                    track_results(state, e, data, &t.host, &connector, &res);
                    return Attempt { results: res, queue };
                }
                Err(why) => last = format!("4.4.1 {} ({addr}): {why}", t.host),
            }
        }
    }
    let results = all(Res::Temp(last));
    track_results(state, e, data, "", &connector, &results);
    Attempt { results, queue }
}

/// Records each recipient's outcome in the message tracking log, where Exchange records the hand-off to the next
/// hop: `SEND` (accepted by the remote server), `DEFER` (will be retried) or `FAIL` (permanent, an NDR follows).
fn track_results(state: &AppState, e: &Entry, data: &[u8], host: &str, connector: &str, results: &[(String, Res)]) {
    let ids = if e.network_id.is_empty() { crate::track::Ids::of(data) } else { crate::track::Ids { internal: e.internal_id, network: e.network_id.clone(), originating: e.account_id.is_some() } };
    for (rcpt, r) in results {
        let (event, source, status) = match r {
            Res::Done => ("SEND", "SMTP", "250 2.6.0 Delivered".to_owned()),
            Res::Relayed(t) => ("SEND", "SMTP", t.clone()),
            Res::Temp(w) => ("DEFER", "SMTP", w.clone()),
            Res::Perm(w) => ("FAIL", "SMTP", w.clone()),
            Res::Unreachable(w) => ("DEFER", "ROUTING", w.clone()),
        };
        let mut ev = crate::track::base(state, event, source, &ids, data);
        ev.sender = crate::track::p2_sender(data);
        ev.return_path = e.sender.clone();
        ev.source_context = host.to_owned();
        // The `server-hostname` is the next hop, `client-hostname` this server (`TrackDefer`, `TrackFail`: `AckDetails`).
        ev.client_hostname = std::mem::replace(&mut ev.server_hostname, host.to_owned());
        ev.connector_id = connector.to_owned();
        ev.directionality = if e.account_id.is_some() { "Originating" } else { "Incoming" }.into();
        crate::track::per_recipient(state, &ev, &[(rcpt.clone(), status)]);
    }
}

// ------------------------------------------------------------------------------------------ SMTP client

#[derive(Debug)]
struct Verifier;
impl rustls::client::danger::ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        use rustls::SignatureScheme::*;
        vec![
            RSA_PKCS1_SHA256,
            RSA_PKCS1_SHA384,
            RSA_PKCS1_SHA512,
            ECDSA_NISTP256_SHA256,
            ECDSA_NISTP384_SHA384,
            ECDSA_NISTP521_SHA512,
            RSA_PSS_SHA256,
            RSA_PSS_SHA384,
            RSA_PSS_SHA512,
            ED25519,
        ]
    }
}

/// TLS client configuration that accepts any certificate (opportunistic TLS, RFC 7435).
pub fn opportunistic_tls() -> tokio_rustls::TlsConnector {
    let cfg = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Verifier))
        .with_no_client_auth();
    tokio_rustls::TlsConnector::from(Arc::new(cfg))
}

/// The connection of an outbound session with the protocol log of the session. Everything this side sends and receives
/// goes through [`send`] and [`reply`], which write the rows.
struct Conn {
    r: BufReader<BoxIo>,
    plog: LogSession,
}

impl Conn {
    fn new(io: BoxIo, plog: &LogSession) -> Conn {
        Conn { r: BufReader::new(io), plog: plog.clone() }
    }

    fn into_inner(self) -> BoxIo {
        self.r.into_inner()
    }
}

impl std::ops::Deref for Conn {
    type Target = BufReader<BoxIo>;
    fn deref(&self) -> &Self::Target {
        &self.r
    }
}

impl std::ops::DerefMut for Conn {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.r
    }
}

async fn reply(c: &mut Conn) -> Result<(u16, Vec<String>), String> {
    let mut lines = Vec::new();
    loop {
        let mut buf = Vec::new();
        let n = timeout(Duration::from_secs(300), (&mut c.r).take(8192).read_until(b'\n', &mut buf))
            .await
            .map_err(|_| "timeout waiting for reply".to_string())?
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("connection closed".into());
        }
        let line = String::from_utf8_lossy(&buf).trim_end().to_owned();
        let code: u16 = line.get(..3).and_then(|c| c.parse().ok()).ok_or_else(|| format!("bad reply: {line}"))?;
        let more = line.as_bytes().get(3) == Some(&b'-');
        lines.push(line.get(4..).unwrap_or("").to_owned());
        if !more {
            if code == 334 {
                c.plog.response('<', "334", &["<authentication information>".to_owned()]);
            } else {
                c.plog.response('<', &code.to_string(), &lines);
            }
            return Ok((code, lines));
        }
        if lines.len() > 200 {
            return Err("reply too long".into());
        }
    }
}

async fn send(c: &mut Conn, line: &str) -> Result<(), String> {
    c.plog.send(line.as_bytes());
    write_line(c, line).await
}

/// Sends a line that carries a credential: the log gets `shown` instead.
async fn send_secret(c: &mut Conn, line: &str, shown: &str) -> Result<(), String> {
    c.plog.send(shown.as_bytes());
    write_line(c, line).await
}

async fn write_line(c: &mut Conn, line: &str) -> Result<(), String> {
    let mut b = line.as_bytes().to_vec();
    b.extend_from_slice(b"\r\n");
    timeout(Duration::from_secs(60), c.get_mut().write_all(&b))
        .await
        .map_err(|_| "timeout writing".to_string())?
        .map_err(|e| e.to_string())
}

/// Splits "5.1.1 text" into the status; falls back to a generic code from the SMTP class.
fn describe(code: u16, lines: &[String]) -> String {
    let text = lines.join(" ");
    let looks_enhanced = text.split(' ').next().is_some_and(|w| {
        let p: Vec<&str> = w.split('.').collect();
        p.len() == 3 && p.iter().all(|x| !x.is_empty() && x.chars().all(|c| c.is_ascii_digit()))
    });
    if looks_enhanced { format!("{text} (SMTP {code})") } else { format!("{}.0.0 {text} (SMTP {code})", code / 100) }
}

fn classify(code: u16, lines: &[String]) -> Res {
    match code {
        200..=299 => Res::Done,
        400..=499 => Res::Temp(describe(code, lines)),
        _ => Res::Perm(describe(code, lines)),
    }
}

/// One SMTP transaction with one host. `Err` means "could not talk to this host, try the next".
async fn deliver_to(
    state: &AppState,
    addr: SocketAddr,
    host: &str,
    e: &Entry,
    data: &[u8],
    conn: Option<&SendConnector>,
) -> Result<Vec<(String, Res)>, String> {
    // First try with opportunistic STARTTLS; if the handshake itself fails, retry once in the clear (not when the
    // Send connector requires TLS).
    match session(state, addr, host, e, data, true, conn).await {
        Err(Fail::TlsHandshake(w)) if !conn.is_some_and(|c| c.require_tls) => {
            tracing::debug!(%addr, "TLS handshake failed ({w}); retrying without TLS");
            session(state, addr, host, e, data, false, conn).await.map_err(|f| f.to_string())
        }
        r => r.map_err(|f| f.to_string()),
    }
}

enum Fail {
    TlsHandshake(String),
    Other(String),
}
impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fail::TlsHandshake(s) | Fail::Other(s) => f.write_str(s),
        }
    }
}
impl From<String> for Fail {
    fn from(s: String) -> Self {
        Fail::Other(s)
    }
}

/// One SMTP session with the SEND protocol log of the Send connector around it.
async fn session(
    state: &AppState,
    addr: SocketAddr,
    host: &str,
    e: &Entry,
    data: &[u8],
    try_tls: bool,
    conn: Option<&SendConnector>,
) -> Result<Vec<(String, Res)>, Fail> {
    let plog = crate::protolog::send_session(state, conn, addr);
    plog.info(Some(b"None"), Some("Set Session Permissions"));
    plog.note("attempting to connect");
    let r = session_on(state, addr, host, e, data, try_tls, conn, &plog).await;
    if plog.connected() {
        let reason = match &r {
            Ok(_) => "Remote",
            Err(f) => {
                let m = f.to_string();
                if m.contains("timeout") {
                    "Timeout"
                } else if m.contains("connection closed") || m.contains("os error") || m.contains("Broken pipe") {
                    "Remote(SocketError)"
                } else {
                    "Local"
                }
            }
        };
        plog.disconnect(reason);
    }
    r
}

#[allow(clippy::too_many_arguments)]
async fn session_on(
    state: &AppState,
    addr: SocketAddr,
    host: &str,
    e: &Entry,
    data: &[u8],
    try_tls: bool,
    conn: Option<&SendConnector>,
    plog: &LogSession,
) -> Result<Vec<(String, Res)>, Fail> {
    let all = |r: Res| e.rcpts.iter().map(|a| (a.clone(), r.clone())).collect::<Vec<_>>();
    let tcp = timeout(Duration::from_secs(30), TcpStream::connect(addr))
        .await
        .map_err(|_| "connect timeout".to_string())?
        .map_err(|er| er.to_string())?;
    if let Ok(local) = tcp.local_addr() {
        plog.set_local(local);
    }
    plog.connect();
    let mut c = Conn::new(Box::new(tcp) as BoxIo, plog);
    let (code, lines) = reply(&mut c).await?;
    if code >= 500 {
        return Ok(all(Res::Perm(describe(code, &lines))));
    }
    if code != 220 {
        return Err(Fail::Other(format!("greeting: {}", describe(code, &lines))));
    }
    // `Fqdn` of the Send connector: the name the connector introduces itself with.
    let ehlo = format!("EHLO {}", conn.and_then(|c| c.fqdn.as_deref()).unwrap_or(&state.config.hostname));
    send(&mut c, &ehlo).await?;
    let (mut code, mut lines) = reply(&mut c).await?;
    if code != 250 {
        return Err(Fail::Other(format!("EHLO: {}", describe(code, &lines))));
    }
    let caps = |lines: &[String]| lines.iter().map(|l| l.to_ascii_uppercase()).collect::<Vec<_>>();
    let mut cap = caps(&lines);
    let mut tls_active = false;
    // `IgnoreSTARTTLS`: the connector never starts TLS even when the server offers it.
    if try_tls && !conn.is_some_and(|c| c.ignore_starttls) && cap.iter().any(|l| l == "STARTTLS") {
        send(&mut c, "STARTTLS").await?;
        let (code2, lines2) = reply(&mut c).await?;
        if code2 == 220 {
            let inner: BoxIo = c.into_inner();
            let name = rustls::pki_types::ServerName::try_from(host.to_owned())
                .unwrap_or_else(|_| rustls::pki_types::ServerName::IpAddress(addr.ip().into()));
            let tls = timeout(Duration::from_secs(60), opportunistic_tls().connect(name, inner))
                .await
                .map_err(|_| Fail::TlsHandshake("handshake timeout".into()))?
                .map_err(|er| Fail::TlsHandshake(er.to_string()))?;
            plog.note(&crate::protolog::client_tls_line(tls.get_ref().1));
            c = Conn::new(Box::new(tls) as BoxIo, plog);
            send(&mut c, &ehlo).await?;
            (code, lines) = reply(&mut c).await?;
            if code != 250 {
                return Err(Fail::Other(format!("EHLO after STARTTLS: {}", describe(code, &lines))));
            }
            cap = caps(&lines);
            tls_active = true;
        } else {
            tracing::debug!(%addr, "STARTTLS refused: {}", describe(code2, &lines2));
        }
    }
    // `RequireTLS`: no mail goes out over a connection without TLS.
    if conn.is_some_and(|c| c.require_tls) && !tls_active {
        let _ = send(&mut c, "QUIT").await;
        return Err(Fail::Other("454 4.7.0 Connection is not TLS encrypted. Recipient organization requires TLS.".into()));
    }
    // `SmartHostAuthMechanism` BasicAuth / BasicAuthRequireTLS: AUTH with the connector's credential.
    if let Some(cn) = conn.filter(|c| c.smart_host_auth.is_basic()) {
        if cn.smart_host_auth == AuthMechanism::BasicAuthRequireTLS && !tls_active {
            let _ = send(&mut c, "QUIT").await;
            return Err(Fail::Other("454 4.7.0 STARTTLS is required to authenticate to the smart host (BasicAuthRequireTLS)".into()));
        }
        smtp_auth(&mut c, &cap, cn).await?;
    }
    let size_limit = cap
        .iter()
        .find_map(|l| l.strip_prefix("SIZE").map(|s| s.trim().parse::<u64>().unwrap_or(0)))
        .unwrap_or(0);
    if size_limit > 0 && data.len() as u64 > size_limit {
        let _ = send(&mut c, "QUIT").await;
        return Ok(all(Res::Perm(format!("5.3.4 Message size exceeds remote limit of {size_limit} bytes"))));
    }
    let utf8_needed = !e.sender.is_ascii() || e.rcpts.iter().any(|r| !r.is_ascii());
    if utf8_needed && !cap.iter().any(|l| l == "SMTPUTF8") {
        let _ = send(&mut c, "QUIT").await;
        return Ok(all(Res::Perm("5.6.7 Remote server does not support internationalized addresses".into())));
    }
    let mut mail = format!("MAIL FROM:<{}>", e.sender);
    if size_limit > 0 || cap.iter().any(|l| l.starts_with("SIZE")) {
        mail.push_str(&format!(" SIZE={}", data.len()));
    }
    if utf8_needed {
        mail.push_str(" SMTPUTF8");
    }
    // DSN parameters go to a server that offers the extension; one that does not leaves the success report to us.
    let remote_dsn = cap.iter().any(|l| l == "DSN");
    if remote_dsn {
        match e.env.ret {
            Ret::Full => mail.push_str(" RET=FULL"),
            Ret::Hdrs => mail.push_str(" RET=HDRS"),
            Ret::Default => {}
        }
        if let Some(id) = e.env.envid.as_deref().filter(|i| !i.is_empty()) {
            mail.push_str(&format!(" ENVID={}", dsn::xtext_encode(id)));
        }
    }
    send(&mut c, &mail).await?;
    let (code, lines) = reply(&mut c).await?;
    if code != 250 {
        let _ = send(&mut c, "QUIT").await;
        // A 4xx at MAIL may be host-specific; try the next host.
        return match classify(code, &lines) {
            Res::Temp(w) => Err(Fail::Other(w)),
            r => Ok(all(r)),
        };
    }
    let mut results: BTreeMap<usize, Res> = BTreeMap::new();
    for (i, r) in e.rcpts.iter().enumerate() {
        let mut rcpt = format!("RCPT TO:<{r}>");
        if remote_dsn {
            let req = e.request(r);
            if let Some(o) = req.orcpt.as_deref() {
                rcpt.push_str(&format!(" ORCPT={}", dsn::xtext_encode(o)));
            }
            if let Some(n) = req.notify.smtp_arg() {
                rcpt.push(' ');
                rcpt.push_str(&n);
            }
        }
        send(&mut c, &rcpt).await?;
        let (code, lines) = reply(&mut c).await?;
        results.insert(i, classify(code, &lines));
    }
    let accepted: Vec<usize> = results.iter().filter(|(_, r)| matches!(r, Res::Done)).map(|(i, _)| *i).collect();
    if accepted.is_empty() {
        let _ = send(&mut c, "RSET").await;
        let _ = send(&mut c, "QUIT").await;
    } else {
        send(&mut c, "DATA").await?;
        let (code, lines) = reply(&mut c).await?;
        if code != 354 {
            let r = classify(code, &lines);
            for i in &accepted {
                results.insert(*i, if matches!(r, Res::Done) { Res::Temp(describe(code, &lines)) } else { r.clone() });
            }
        } else {
            let body = dot_stuff(data);
            timeout(Duration::from_secs(600), async {
                c.get_mut().write_all(&body).await?;
                c.get_mut().flush().await
            })
            .await
            .map_err(|_| "timeout sending data".to_string())?
            .map_err(|er| er.to_string())?;
            let (code, lines) = reply(&mut c).await?;
            let r = classify(code, &lines);
            for i in &accepted {
                let relay = matches!(r, Res::Done) && !remote_dsn && e.request(&e.rcpts[*i]).notify.wants_success();
                results.insert(*i, if relay { Res::Relayed(format!("{code} {}", lines.join(" "))) } else { r.clone() });
            }
        }
        let _ = send(&mut c, "QUIT").await;
    }
    Ok(e.rcpts.iter().enumerate().map(|(i, a)| (a.clone(), results.remove(&i).unwrap_or(Res::Done))).collect())
}

/// `AUTH PLAIN` (or `LOGIN` when the server only offers that) with the credential of a Send connector.
/// A failure is not delivery to a host that refused the message: the message stays queued.
async fn smtp_auth(c: &mut Conn, cap: &[String], conn: &SendConnector) -> Result<(), Fail> {
    use base64::Engine;
    let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
    let (Some(user), Some(pass)) = (conn.user.as_deref(), conn.password.as_deref()) else {
        return Err(Fail::Other("The Send connector has no credential".into()));
    };
    let mechs: Vec<&str> = cap.iter().filter_map(|l| l.strip_prefix("AUTH ").or_else(|| l.strip_prefix("AUTH="))).flat_map(|m| m.split_whitespace()).collect();
    if mechs.contains(&"PLAIN") {
        send_secret(c, &format!("AUTH PLAIN {}", b64(format!("\0{user}\0{pass}").as_bytes())), "AUTH PLAIN").await?;
        let (code, lines) = reply(c).await?;
        if code == 235 {
            return Ok(());
        }
        return Err(Fail::Other(format!("authentication to the smart host failed: {}", describe(code, &lines))));
    }
    if mechs.contains(&"LOGIN") {
        send(c, "AUTH LOGIN").await?;
        let (code, lines) = reply(c).await?;
        if code != 334 {
            return Err(Fail::Other(format!("authentication to the smart host failed: {}", describe(code, &lines))));
        }
        send_secret(c, &b64(user.as_bytes()), "<Binary Data>").await?;
        let (code, lines) = reply(c).await?;
        if code != 334 {
            return Err(Fail::Other(format!("authentication to the smart host failed: {}", describe(code, &lines))));
        }
        send_secret(c, &b64(pass.as_bytes()), "<Binary Data>").await?;
        let (code, lines) = reply(c).await?;
        if code == 235 {
            return Ok(());
        }
        return Err(Fail::Other(format!("authentication to the smart host failed: {}", describe(code, &lines))));
    }
    Err(Fail::Other("the smart host offers no AUTH PLAIN or LOGIN".into()))
}

/// Normalises line endings to CRLF, dot-stuffs and appends the terminator.
pub(crate) fn dot_stuff(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    let mut at_line_start = true;
    let mut prev = 0u8;
    for &b in data {
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        if at_line_start && b == b'.' {
            out.push(b'.');
        }
        out.push(b);
        at_line_start = b == b'\n';
        prev = b;
    }
    if !out.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b".\r\n");
    out
}

// ------------------------------------------------------------------------------------------ reports

/// Reports the failed recipients to the sender, except those that asked for no failure report
/// (`NOTIFY` without FAILURE).
async fn send_ndr(state: &AppState, e: &Entry, failed: &[(String, String)], original: &[u8]) {
    let list = failure_rcpts(failed, &e.dsn);
    for (rcpt, why) in failed.iter().filter(|(r, _)| !list.iter().any(|l| l.address == *r)) {
        tracing::info!(id = %e.id, sender = %e.sender, %rcpt, %why, "delivery failed; no report to the sender, because none was asked for (NOTIFY) or the message failed DMARC");
    }
    if list.is_empty() {
        return;
    }
    if e.account_id.is_none() && e.sender.is_empty() {
        // Never answer the null sender.
        let rcpts: Vec<String> = list.iter().map(|r| r.address.clone()).collect();
        crate::track::badmail(state, original, &rcpts, "NDRing a mail recipient that requires a DSN");
        return;
    }
    let report = Report { kind: Kind::Failed, to: &e.sender, env: &e.env, rcpts: &list, original, remote_mta: None, expiry: None };
    dsn::send(state, e.account_id, &report).await;
}

fn failure_rcpts(failed: &[(String, String)], requests: &[(String, RcptDsn)]) -> Vec<DsnRcpt> {
    failed
        .iter()
        .filter_map(|(addr, why)| {
            let req = delivery::request_for(requests, addr).cloned().unwrap_or_default();
            req.notify.wants_failure().then(|| {
                let mut r = DsnRcpt::new(addr, req.orcpt, &why.replace(['\r', '\n'], " "));
                if r.status.is_empty() {
                    r.status = "5.0.0".into();
                }
                r.explanation = Some(crate::route::friendly(why).unwrap_or(why).to_owned());
                r
            })
        })
        .collect()
}

/// Sends the NDR for recipients refused while the message was being resolved (not queued: nothing to retry).
/// The report goes to the authenticated sender, else to the local mailbox the envelope sender belongs to.
pub async fn send_failure_ndr(
    state: &AppState,
    sender: &str,
    account_id: Option<i64>,
    failed: &[(String, String)],
    original: &[u8],
    env: &Envelope,
    requests: &[(String, RcptDsn)],
) {
    let list = failure_rcpts(failed, requests);
    if list.is_empty() {
        return;
    }
    if sender.is_empty() && account_id.is_none() {
        // Never answer the null sender: a report that cannot be delivered ends here (lab T3: BADMAIL DSN).
        let rcpts: Vec<String> = list.iter().map(|r| r.address.clone()).collect();
        crate::track::badmail(state, original, &rcpts, "NDRing a mail recipient that requires a DSN");
        return;
    }
    let report = Report { kind: Kind::Failed, to: sender, env, rcpts: &list, original, remote_mta: None, expiry: None };
    dsn::send(state, account_id, &report).await;
}

#[allow(dead_code)]
fn _assert_io(_: &dyn Io) {}
