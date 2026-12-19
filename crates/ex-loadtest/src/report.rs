//! Periodic and final reports, ramp control, memory guard.

use crate::stats::{CONNS, CONNS_PEAK, OpAcc, Window, pct};
use crate::{Ctx, RunArgs, sys};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Operations whose latency is judged by the ramp controller (request/response, size independent).
const INTERACTIVE: &[&str] = &["imap.login", "imap.select", "imap.fetch_new", "eas.sync", "ews.finditem", "smtp.connect_auth", "imap.connect"];

fn ms(us: u32) -> f64 {
    us as f64 / 1000.0
}

fn proto_of(op: &str) -> &str {
    op.split('.').next().unwrap_or(op)
}

fn print_table(ops: &BTreeMap<String, OpAcc>, secs: f64, windowed: bool) {
    println!("  {:<20} {:>8} {:>8} {:>9} {:>9} {:>9} {:>6}", "operation", "n", "per s", "p50 ms", "p95 ms", "p99 ms", "errors");
    for (k, a) in ops {
        let (n, e) = if windowed { (a.win_ok, a.win_err) } else { (a.ok, a.err) };
        let mut lat = if windowed { a.win.clone() } else { a.all.clone() };
        let (p50, p95, p99) = (pct(&mut lat, 0.5), pct(&mut lat, 0.95), pct(&mut lat, 0.99));
        let lat_s = if lat.is_empty() { format!("{:>9} {:>9} {:>9}", "-", "-", "-") } else { format!("{:>9.1} {:>9.1} {:>9.1}", ms(p50), ms(p95), ms(p99)) };
        println!("  {k:<20} {n:>8} {:>8.2} {lat_s} {e:>6}", n as f64 / secs);
    }
}

fn print_protocols(ops: &BTreeMap<String, OpAcc>, secs: f64, windowed: bool) {
    let mut by: BTreeMap<&str, u64> = BTreeMap::new();
    for (k, a) in ops {
        if k.ends_with(".session") {
            continue;
        }
        *by.entry(proto_of(k)).or_default() += if windowed { a.win_ok } else { a.ok };
    }
    let s: Vec<String> = by.iter().map(|(p, n)| format!("{p} {:.1}/s", *n as f64 / secs)).collect();
    println!("  ops/s by protocol: {}", s.join("  |  "));
}

fn print_delivery(d: &BTreeMap<String, OpAcc>, windowed: bool) {
    for (k, a) in d {
        let mut lat = if windowed { a.win.clone() } else { a.all.clone() };
        if lat.is_empty() {
            continue;
        }
        println!("  delivery {k:<10} n={:<6} p50 {:>9.0} ms  p95 {:>9.0} ms  p99 {:>9.0} ms", lat.len(), ms(pct(&mut lat, 0.5)), ms(pct(&mut lat, 0.95)), ms(pct(&mut lat, 0.99)));
    }
}

pub async fn run_reporter(ctx: Arc<Ctx>, a: &RunArgs, ramp_stopped: Arc<AtomicBool>, spawn_done: Arc<AtomicBool>) -> anyhow::Result<()> {
    let t0 = Instant::now();
    let mut meter = a.server_pid.map(sys::CpuMeter::new);
    let me = std::process::id();
    let mut my_meter = sys::CpuMeter::new(me);
    let mut tick = tokio::time::interval(Duration::from_secs(a.report_secs));
    tick.tick().await;
    let mut last = Instant::now();
    let (mut breaches, mut stopped_at, mut stop_reason) = (0u32, None::<(usize, f64)>, String::new());
    let (mut peak_rss, mut peak_cpu, mut peak_fds) = (0f64, 0f64, 0usize);
    let mut aborted = None::<String>;
    let mut hold_start: Option<Instant> = None;
    let mut mem_check = tokio::time::interval(Duration::from_secs(2));
    let mut min_avail = f64::MAX;
    loop {
        tokio::select! {
            _ = mem_check.tick() => {
                let avail = sys::mem_available_gb();
                min_avail = min_avail.min(avail);
                if avail < a.min_free_gb {
                    aborted = Some(format!("MemAvailable {avail:.1} GB below the {:.1} GB floor", a.min_free_gb));
                    break;
                }
                if t0.elapsed().as_secs() >= a.max_secs {
                    aborted = Some(format!("--max-secs {} reached", a.max_secs));
                    break;
                }
                if hold_start.is_none() && (spawn_done.load(Ordering::Relaxed) || ramp_stopped.load(Ordering::Relaxed)) {
                    hold_start = Some(Instant::now());
                }
                if let Some(h) = hold_start {
                    if h.elapsed().as_secs() >= a.hold_secs {
                        break;
                    }
                }
            }
            _ = tick.tick() => {
                let dt = last.elapsed().as_secs_f64();
                last = Instant::now();
                let w: Window = ctx.stats.take_window();
                let users = ctx.active.load(Ordering::Relaxed);
                let srv = meter.as_mut().map(|m| m.tick());
                let (mine, my_cpu) = my_meter.tick();
                let avail = sys::mem_available_gb();
                min_avail = min_avail.min(avail);
                let mut line = format!("[t={:>4.0}s] users={users}/{} conns={} client: rss={:.0}MB cpu={:.0}% | memavail={avail:.1}GB", t0.elapsed().as_secs_f64(), a.users, CONNS.load(Ordering::Relaxed), mine.rss_mb, my_cpu);
                if let Some((s, cpu)) = srv {
                    line.push_str(&format!(" | server: rss={:.0}MB cpu={cpu:.0}% fds={} threads={}{}", s.rss_mb, s.fds, s.threads, if s.alive { "" } else { " DEAD" }));
                    peak_rss = peak_rss.max(s.rss_mb);
                    peak_cpu = peak_cpu.max(cpu);
                    peak_fds = peak_fds.max(s.fds);
                }
                println!("{line}");
                print_protocols(&w.ops, dt, true);
                print_table(&w.ops, dt, true);
                print_delivery(&w.delivery, true);
                if !w.errors.is_empty() {
                    println!("  errors this window: {}", w.errors.iter().map(|(k, n)| format!("{k}={n}")).collect::<Vec<_>>().join(" "));
                }
                // ramp control
                let (mut ok, mut err) = (0u64, 0u64);
                for (k, o) in &w.ops {
                    if k.ends_with(".session") {
                        continue;
                    }
                    ok += o.win_ok;
                    err += o.win_err;
                }
                let rate = if ok + err > 0 { err as f64 / (ok + err) as f64 } else { 0.0 };
                let mut worst = 0u32;
                let mut worst_op = "";
                for k in INTERACTIVE {
                    if let Some(o) = w.ops.get(*k) {
                        if o.win.len() >= 5 {
                            let p = pct(&mut o.win.clone(), 0.99);
                            if p > worst { worst = p; worst_op = k; }
                        }
                    }
                }
                let dead = srv.map(|(s, _)| !s.alive).unwrap_or(false);
                if dead {
                    aborted = Some("server process is gone".into());
                    break;
                }
                let bad = users >= 5 && (rate > a.max_error_rate || ms(worst) > a.max_p99_ms as f64);
                if bad { breaches += 1 } else { breaches = 0 }
                println!("  window: error rate {:.2}%  worst interactive p99 {:.0} ms ({worst_op}){}", rate * 100.0, ms(worst), if bad { "  <-- over threshold" } else { "" });
                if breaches >= 2 && !ramp_stopped.load(Ordering::Relaxed) && !spawn_done.load(Ordering::Relaxed) {
                    ramp_stopped.store(true, Ordering::Relaxed);
                    stopped_at = Some((users, t0.elapsed().as_secs_f64()));
                    stop_reason = format!("error rate {:.2}% / worst p99 {:.0} ms ({worst_op}) over thresholds ({:.1}% / {} ms) in two consecutive windows", rate * 100.0, ms(worst), a.max_error_rate * 100.0, a.max_p99_ms);
                    println!("  *** ramp stopped at {users} users: {stop_reason}");
                }
            }
        }
    }
    ctx.stop.store(true, Ordering::Relaxed);
    let secs = t0.elapsed().as_secs_f64();
    println!("\n==================== FINAL ({secs:.0}s, {} users active) ====================", ctx.active.load(Ordering::Relaxed));
    if let Some(r) = &aborted {
        println!("run ended early: {r}");
    }
    let (ops, delivery, errors, samples) = ctx.stats.final_view();
    print_protocols(&ops, secs, false);
    print_table(&ops, secs, false);
    print_delivery(&delivery, false);
    println!("  errors by kind:");
    if errors.is_empty() {
        println!("    none");
    }
    for (k, n) in &errors {
        println!("    {k}: {n}   e.g. {:?}", samples.get(k).map(|v| &v[0]));
    }
    println!("  peak open client connections: {}", CONNS_PEAK.load(Ordering::Relaxed));
    if let Some(m) = &meter {
        println!("  server: peak rss {peak_rss:.0} MB, peak cpu {peak_cpu:.0}% of one core (10s window), peak fds {peak_fds}, total cpu {:.0} s ({:.0}% avg of one core)", m.total_secs(), m.total_secs() / secs * 100.0);
    }
    println!("  client: total cpu {:.0} s; min MemAvailable seen {min_avail:.1} GB", my_meter.total_secs());
    match stopped_at {
        Some((u, t)) => println!("  CAPACITY: ramp stopped at {u} users after {t:.0}s: {stop_reason}"),
        None => println!("  CAPACITY: thresholds never exceeded up to {} users", ctx.active.load(Ordering::Relaxed)),
    }
    Ok(())
}
