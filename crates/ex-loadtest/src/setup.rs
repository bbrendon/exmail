//! `setup`: create users through the public CLI and seed mailboxes through SMTP.

use crate::msg::Rng;
use crate::stats::Stats;
use crate::{Ctx, Target, check_host, user_addr, user_pw};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Semaphore;

pub async fn run(t: Target, exmail: Option<String>, config: Option<String>, parallel: usize, seed: usize, conc: usize, large_share: f64) -> anyhow::Result<()> {
    let ip = check_host(&t)?;
    if let Some(bin) = exmail {
        let cfg = config.ok_or_else(|| anyhow::anyhow!("--config is required with --exmail"))?;
        let list = Command::new(&bin).args(["-c", &cfg, "user", "list"]).output().await?;
        anyhow::ensure!(list.status.success(), "user list failed: {}", String::from_utf8_lossy(&list.stderr));
        let existing: std::collections::HashSet<String> = String::from_utf8_lossy(&list.stdout).lines().filter_map(|l| l.split('\t').next()).map(str::to_owned).collect();
        let sem = Arc::new(Semaphore::new(parallel));
        let done = Arc::new(AtomicUsize::new(0));
        let failed = Arc::new(AtomicUsize::new(0));
        let t0 = Instant::now();
        let mut tasks = Vec::new();
        for i in 0..t.total_users {
            let addr = user_addr(&t.prefix, &t.domain, i);
            if existing.contains(&addr) {
                continue;
            }
            let pw = user_pw(&t.prefix, i);
            let (bin, cfg, sem, done, failed) = (bin.clone(), cfg.clone(), sem.clone(), done.clone(), failed.clone());
            tasks.push(tokio::spawn(async move {
                let _p = sem.acquire().await.unwrap();
                for attempt in 0..6 {
                    let mut ch = Command::new(&bin)
                        .args(["-c", &cfg, "user", "add", &addr, "--name", &format!("Load User {i}")])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::piped())
                        .spawn()
                        .expect("spawn exmail");
                    ch.stdin.take().unwrap().write_all(format!("{pw}\n").as_bytes()).await.ok();
                    let out = ch.wait_with_output().await.expect("wait");
                    if out.status.success() {
                        done.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                    if attempt == 5 {
                        eprintln!("user add {addr} failed: {}", String::from_utf8_lossy(&out.stderr).trim());
                    }
                    tokio::time::sleep(Duration::from_millis(100 * (attempt + 1))).await;
                }
                failed.fetch_add(1, Ordering::Relaxed);
            }));
        }
        let n = tasks.len();
        for t in tasks {
            let _ = t.await;
        }
        let secs = t0.elapsed().as_secs_f64();
        println!("users: {} existing, {} created in {secs:.1}s ({:.1}/s), {} failed", existing.len(), done.load(Ordering::Relaxed), n as f64 / secs.max(0.001), failed.load(Ordering::Relaxed));
    }
    if seed > 0 {
        let ctx = Arc::new(Ctx {
            ip,
            p_https: t.https_port,
            p_smtp: t.smtp_port,
            p_submission: t.submission_port,
            p_imaps: t.imaps_port,
            domain: t.domain.clone(),
            prefix: t.prefix.clone(),
            op_timeout: 120,
            idle_refresh: 0,
            eas_heartbeat: 0,
            large_share,
            stats: Stats::default(),
            pool: crate::msg::Pool::new(),
            stop: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            inflight: Arc::new(Semaphore::new(1)),
        });
        let sem = Arc::new(Semaphore::new(conc));
        let t0 = Instant::now();
        let total = t.total_users * seed;
        let mut tasks = Vec::new();
        let mut rng = Rng::new(5);
        for i in 0..t.total_users {
            for _ in 0..seed {
                let p = sem.clone().acquire_owned().await.unwrap();
                let to = ctx.login(i);
                let mut m = ctx.pool.build(&mut rng, "seed@elsewhere.net", &to, large_share);
                m.id ^= 1;
                let c = ctx.clone();
                tasks.push(tokio::spawn(async move {
                    let _p = p;
                    for _ in 0..3 {
                        if crate::smtp::inbound(&c, crate::msg::Msg { id: m.id, from: m.from.clone(), to: m.to.clone(), content_type: m.content_type.clone(), payload: m.payload.clone(), large: m.large }, "smtp.seed").await.is_ok() {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }));
                if tasks.len() >= 4096 {
                    for t in tasks.drain(..) {
                        let _ = t.await;
                    }
                    eprintln!("seeded {}/{} ({:.0}s)", i * seed, total, t0.elapsed().as_secs_f64());
                }
            }
        }
        for t in tasks {
            let _ = t.await;
        }
        let (ops, _, errs, samples) = ctx.stats.final_view();
        let a = ops.get("smtp.seed").cloned().unwrap_or_default();
        let secs = t0.elapsed().as_secs_f64();
        println!("seed: {total} messages requested, {} delivered, {} failed attempts, {secs:.1}s ({:.0} msg/s)", a.ok, a.err, a.ok as f64 / secs.max(0.001));
        for (k, n) in errs {
            println!("  error {k}: {n} e.g. {:?}", samples.get(&k));
        }
    }
    Ok(())
}
