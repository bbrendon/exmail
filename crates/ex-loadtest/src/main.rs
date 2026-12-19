//! `exmail-load`: simulates many mail users against an exmail on this machine.
//!
//! Loopback only: any other target is refused unless `--allow-remote` is given.

#![allow(clippy::collapsible_if, clippy::type_complexity, clippy::needless_late_init)]

mod eas;
mod ews;
mod http;
mod imap;
mod msg;
mod net;
mod report;
mod setup;
mod smtp;
mod stats;
mod sys;

use clap::{Args, Parser, Subcommand};
use msg::{Pool, Rng};
use stats::{LErr, Res, Stats};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

#[derive(Parser)]
#[command(version, about = "Load test for exmail (loopback only)")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create users (through `exmail user add`) and/or seed mailboxes via SMTP.
    Setup(SetupArgs),
    /// Simulate users and report.
    Run(RunArgs),
}

#[derive(Args, Clone)]
pub struct Target {
    /// Server address; must be loopback.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: String,
    /// Allow a non-loopback --host (refused otherwise).
    #[arg(long)]
    pub allow_remote: bool,
    #[arg(long, default_value_t = 18443)]
    pub https_port: u16,
    #[arg(long, default_value_t = 18025)]
    pub smtp_port: u16,
    #[arg(long, default_value_t = 18587)]
    pub submission_port: u16,
    #[arg(long, default_value_t = 18993)]
    pub imaps_port: u16,
    /// Mail domain of the simulated users (must be a domain of the server).
    #[arg(long, default_value = "load.test")]
    pub domain: String,
    /// Local part prefix: users are `<prefix><n>@<domain>`.
    #[arg(long, default_value = "u")]
    pub prefix: String,
    /// Total number of users that exist (setup creates them, run uses the first --users of them).
    #[arg(long, default_value_t = 10)]
    pub total_users: usize,
}

#[derive(Args)]
struct SetupArgs {
    #[command(flatten)]
    t: Target,
    /// Path to the exmail binary: create the users with `exmail -c <config> user add` (server may be stopped or running).
    #[arg(long)]
    exmail: Option<String>,
    #[arg(long)]
    config: Option<String>,
    /// Parallel `user add` processes.
    #[arg(long, default_value_t = 16)]
    parallel: usize,
    /// Deliver this many messages to every mailbox through port 25 (server must be running).
    #[arg(long, default_value_t = 0)]
    seed: usize,
    #[arg(long, default_value_t = 64)]
    seed_concurrency: usize,
    #[arg(long, default_value_t = 0.03)]
    large_share: f64,
}

#[derive(Args)]
struct RunArgs {
    #[command(flatten)]
    t: Target,
    /// Users to simulate at the end of the ramp.
    #[arg(long)]
    users: usize,
    /// Seconds over which users are started (linear ramp).
    #[arg(long, default_value_t = 60)]
    ramp_secs: u64,
    /// Seconds to keep running after the ramp ends or is stopped.
    #[arg(long, default_value_t = 120)]
    hold_secs: u64,
    /// Hard cap on the whole run.
    #[arg(long, default_value_t = 840)]
    max_secs: u64,
    /// Time-scale factor: all per-day rates and client intervals are compressed by this factor.
    #[arg(long, default_value_t = 60.0)]
    scale: f64,
    /// Length of the simulated working day in hours.
    #[arg(long, default_value_t = 8.0)]
    day_hours: f64,
    #[arg(long, default_value_t = 10.0)]
    sent_per_day: f64,
    /// Total received per user per day (sent mail from other simulated users counts as received; the rest arrives on port 25).
    #[arg(long, default_value_t = 50.0)]
    recv_per_day: f64,
    /// Receiving client mix: idle=IMAP IDLE, poll=IMAP polling, eas=ActiveSync Ping, ews=EWS FindItem.
    #[arg(long, default_value = "idle=0.3,poll=0.3,eas=0.3,ews=0.1")]
    mix: String,
    /// Real-time polling interval of IMAP/EWS clients (divided by --scale).
    #[arg(long, default_value_t = 300.0)]
    poll_secs: f64,
    #[arg(long, default_value_t = 120)]
    eas_heartbeat: u64,
    /// IMAP IDLE is left and re-entered after this many seconds.
    #[arg(long, default_value_t = 600)]
    idle_refresh: u64,
    #[arg(long, default_value_t = 0.03)]
    large_share: f64,
    /// Per-operation timeout in seconds.
    #[arg(long, default_value_t = 60)]
    op_timeout: u64,
    /// Stop the ramp when the error rate of a 10 s window exceeds this (two windows in a row).
    #[arg(long, default_value_t = 0.02)]
    max_error_rate: f64,
    /// Stop the ramp when the worst p99 of the interactive operations exceeds this many ms.
    #[arg(long, default_value_t = 3000)]
    max_p99_ms: u64,
    /// Abort the run when MemAvailable falls below this many GB.
    #[arg(long, default_value_t = 8.0)]
    min_free_gb: f64,
    /// PID of the server process (for RSS/CPU).
    #[arg(long)]
    server_pid: Option<u32>,
    #[arg(long, default_value_t = 10)]
    report_secs: u64,
    /// Maximum concurrent in-flight submissions of the client itself.
    #[arg(long, default_value_t = 1500)]
    max_inflight: usize,
}

pub struct Ctx {
    pub ip: IpAddr,
    pub p_https: u16,
    pub p_smtp: u16,
    pub p_submission: u16,
    pub p_imaps: u16,
    pub domain: String,
    pub prefix: String,
    pub op_timeout: u64,
    pub idle_refresh: u64,
    pub eas_heartbeat: u64,
    pub large_share: f64,
    pub stats: Stats,
    pub pool: Pool,
    pub stop: AtomicBool,
    pub active: AtomicUsize,
    pub inflight: Arc<Semaphore>,
}

impl Ctx {
    pub fn addr(&self, port: u16) -> SocketAddr {
        SocketAddr::new(self.ip, port)
    }
    pub fn login(&self, i: usize) -> String {
        user_addr(&self.prefix, &self.domain, i)
    }
    pub fn password(&self, i: usize) -> String {
        user_pw(&self.prefix, i)
    }
    pub fn inflight_permit(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.inflight.clone().try_acquire_owned().ok()
    }
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    /// Runs one timed operation and records latency or the error.
    pub async fn op<T>(&self, name: &'static str, fut: impl std::future::Future<Output = Res<T>>) -> Res<T> {
        let t0 = std::time::Instant::now();
        let r = match tokio::time::timeout(Duration::from_secs(self.op_timeout), fut).await {
            Ok(r) => r,
            Err(_) => Err(LErr::new("timeout", format!("{name} exceeded {}s", self.op_timeout))),
        };
        match r {
            Ok(v) => {
                self.stats.ok(name, t0.elapsed());
                Ok(v)
            }
            Err(mut e) => {
                self.stats.err(name, &e);
                e.counted = true;
                Err(e)
            }
        }
    }
    /// Session-level failure; skipped when an inner operation already recorded it.
    pub fn sess_err(&self, name: &str, e: &LErr) {
        if !e.counted {
            self.stats.err(name, e);
        }
    }
}

pub fn user_addr(prefix: &str, domain: &str, i: usize) -> String {
    format!("{prefix}{i}@{domain}")
}
pub fn user_pw(prefix: &str, i: usize) -> String {
    format!("Pw-{prefix}{i}-load")
}

pub fn check_host(t: &Target) -> anyhow::Result<IpAddr> {
    let ip: IpAddr = if t.host == "localhost" { "127.0.0.1".parse()? } else { t.host.parse().map_err(|_| anyhow::anyhow!("--host must be an IP address or localhost"))? };
    if !ip.is_loopback() && !t.allow_remote {
        anyhow::bail!("refusing to load-test {ip}: only loopback targets are allowed (use --allow-remote to override)");
    }
    Ok(ip)
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async {
        match cli.cmd {
            Cmd::Setup(a) => setup::run(a.t, a.exmail, a.config, a.parallel, a.seed, a.seed_concurrency, a.large_share).await,
            Cmd::Run(a) => run(a).await,
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Idle,
    Poll,
    Eas,
    Ews,
}

fn parse_mix(s: &str) -> anyhow::Result<[(Mode, f64); 4]> {
    let mut m = [(Mode::Idle, 0.0), (Mode::Poll, 0.0), (Mode::Eas, 0.0), (Mode::Ews, 0.0)];
    for part in s.split(',') {
        let (k, v) = part.split_once('=').ok_or_else(|| anyhow::anyhow!("bad --mix entry {part:?}"))?;
        let v: f64 = v.parse()?;
        let i = match k.trim() {
            "idle" => 0,
            "poll" => 1,
            "eas" => 2,
            "ews" => 3,
            o => anyhow::bail!("unknown mix key {o}"),
        };
        m[i].1 = v;
    }
    let total: f64 = m.iter().map(|x| x.1).sum();
    for x in m.iter_mut() {
        x.1 /= total;
    }
    Ok(m)
}

/// Low-discrepancy assignment so that even 10 users follow the mix closely.
fn mode_of(i: usize, mix: &[(Mode, f64); 4]) -> Mode {
    let f = (i as f64 * 0.618_033_988_749_895 + 0.1).fract();
    let mut acc = 0.0;
    for (m, share) in mix {
        acc += share;
        if f < acc {
            return *m;
        }
    }
    mix[3].0
}

async fn run(a: RunArgs) -> anyhow::Result<()> {
    let ip = check_host(&a.t)?;
    anyhow::ensure!(a.users <= a.t.total_users, "--users exceeds --total-users (the users that exist)");
    anyhow::ensure!(a.scale > 0.0, "--scale must be positive");
    let mix = parse_mix(&a.mix)?;
    let avail = sys::mem_available_gb();
    anyhow::ensure!(avail > a.min_free_gb + 2.0, "only {avail:.1} GB available; refusing to start");
    let ctx = Arc::new(Ctx {
        ip,
        p_https: a.t.https_port,
        p_smtp: a.t.smtp_port,
        p_submission: a.t.submission_port,
        p_imaps: a.t.imaps_port,
        domain: a.t.domain.clone(),
        prefix: a.t.prefix.clone(),
        op_timeout: a.op_timeout,
        idle_refresh: a.idle_refresh,
        eas_heartbeat: a.eas_heartbeat,
        large_share: a.large_share,
        stats: Stats::default(),
        pool: Pool::new(),
        stop: AtomicBool::new(false),
        active: AtomicUsize::new(0),
        inflight: Arc::new(Semaphore::new(a.max_inflight)),
    });
    let day = a.day_hours * 3600.0;
    let sent_rate = a.sent_per_day * a.scale / day; // per user per second
    let ext_rate = (a.recv_per_day - a.sent_per_day).max(0.0) * a.scale / day;
    let poll_every = Duration::from_secs_f64((a.poll_secs / a.scale).max(1.0));
    let ramp_stopped = Arc::new(AtomicBool::new(false));
    println!(
        "exmail-load: {} users over {}s ramp, hold {}s, scale x{} (1 simulated day = {:.0}s): per user {:.4} sent/s, {:.4} external received/s, poll every {:.1}s; mix {:?}",
        a.users, a.ramp_secs, a.hold_secs, a.scale, day / a.scale, sent_rate, ext_rate, poll_every.as_secs_f64(),
        mix.iter().map(|(m, s)| format!("{m:?}={:.0}%", s * 100.0)).collect::<Vec<_>>()
    );

    // user spawner (the ramp)
    let spawn_done = Arc::new(AtomicBool::new(false));
    {
        let (ctx, ramp_stopped, spawn_done) = (ctx.clone(), ramp_stopped.clone(), spawn_done.clone());
        let (n, ramp) = (a.users, a.ramp_secs as f64);
        tokio::spawn(async move {
            let t0 = tokio::time::Instant::now();
            for i in 0..n {
                tokio::time::sleep_until(t0 + Duration::from_secs_f64(ramp * i as f64 / n as f64)).await;
                if ramp_stopped.load(Ordering::Relaxed) || ctx.stopped() {
                    break;
                }
                start_user(&ctx, i, mode_of(i, &mix), sent_rate, poll_every);
            }
            spawn_done.store(true, Ordering::Relaxed);
        });
    }
    // external mail on port 25 (Poisson, rate follows the number of active users)
    if ext_rate > 0.0 {
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let mut rng = Rng::new(99);
            while !ctx.stopped() {
                let active = ctx.active.load(Ordering::Relaxed);
                if active == 0 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
                let dt = rng.exp(1.0 / (active as f64 * ext_rate)).min(1.0);
                tokio::time::sleep(Duration::from_secs_f64(dt)).await;
                let to = ctx.login(rng.below(active));
                let m = ctx.pool.build(&mut rng, "sender@elsewhere.net", &to, ctx.large_share);
                match ctx.inflight_permit() {
                    Some(p) => {
                        let c = ctx.clone();
                        tokio::spawn(async move {
                            let _p = p;
                            let _ = smtp::inbound(&c, m, "smtp.inbound").await;
                        });
                    }
                    None => ctx.stats.err("client.overload", &LErr::new("overload", "too many in-flight sends")),
                }
            }
        });
    }
    report::run_reporter(ctx, &a, ramp_stopped, spawn_done).await
}

fn start_user(ctx: &Arc<Ctx>, i: usize, mode: Mode, sent_rate: f64, poll_every: Duration) {
    let mut rng = Rng::new(i as u64 + 1);
    ctx.active.fetch_add(1, Ordering::Relaxed);
    // sender
    if sent_rate > 0.0 {
        let c = ctx.clone();
        let mean = 1.0 / sent_rate;
        let mut r = Rng::new(i as u64 + 1000);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs_f64(r.f() * mean)).await;
            while !c.stopped() {
                let active = c.active.load(Ordering::Relaxed);
                if active >= 2 {
                    let mut to = r.below(active);
                    if to == i {
                        to = (to + 1) % active;
                    }
                    let m = c.pool.build(&mut r, &c.login(i), &c.login(to), c.large_share);
                    let c2 = c.clone();
                    match c.inflight_permit() {
                        Some(p) => {
                            tokio::spawn(async move {
                                let _p = p;
                                let _ = smtp::submit(&c2, i, m).await;
                            });
                        }
                        None => c.stats.err("client.overload", &LErr::new("overload", "too many in-flight sends")),
                    }
                }
                tokio::time::sleep(Duration::from_secs_f64(r.exp(mean))).await;
            }
        });
    }
    let c = ctx.clone();
    let offset = Duration::from_secs_f64(rng.f() * poll_every.as_secs_f64());
    match mode {
        Mode::Idle => {
            tokio::spawn(async move { imap::idle_user(&c, i).await });
        }
        Mode::Poll => {
            tokio::spawn(async move { imap::poll_user(&c, i, poll_every, offset).await });
        }
        Mode::Eas => {
            tokio::spawn(async move { eas::eas_user(&c, i).await });
        }
        Mode::Ews => {
            tokio::spawn(async move { ews::ews_user(&c, i, poll_every, offset).await });
        }
    }
}
