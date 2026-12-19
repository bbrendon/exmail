//! /proc readers: machine memory and per-process RSS / CPU.

use std::time::Instant;

pub fn mem_available_gb() -> f64 {
    let s = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    s.lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))
        .and_then(|v| v.split_whitespace().next()?.parse::<f64>().ok())
        .map(|kb| kb / 1024.0 / 1024.0)
        .unwrap_or(f64::MAX)
}

#[derive(Clone, Copy, Default)]
pub struct ProcSample {
    pub rss_mb: f64,
    pub threads: u64,
    pub fds: usize,
    pub cpu_ticks: u64,
    pub alive: bool,
}

pub fn sample(pid: u32) -> ProcSample {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let get = |k: &str| status.lines().find_map(|l| l.strip_prefix(k)).and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok());
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    // fields after the ")" of comm: state is 3rd overall; utime/stime are 14th/15th overall
    let after = stat.rsplit_once(')').map(|x| x.1).unwrap_or("");
    let f: Vec<&str> = after.split_whitespace().collect();
    let ticks = f.get(11).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) + f.get(12).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    ProcSample {
        rss_mb: get("VmRSS:").unwrap_or(0) as f64 / 1024.0,
        threads: get("Threads:").unwrap_or(0),
        fds: std::fs::read_dir(format!("/proc/{pid}/fd")).map(|d| d.count()).unwrap_or(0),
        cpu_ticks: ticks,
        alive: !status.is_empty(),
    }
}

/// Tracks CPU use between calls (percent of one core; clock ticks are 100 Hz on Linux).
pub struct CpuMeter {
    pid: u32,
    last: (Instant, u64),
    pub total_start: u64,
}

impl CpuMeter {
    pub fn new(pid: u32) -> Self {
        let s = sample(pid);
        CpuMeter { pid, last: (Instant::now(), s.cpu_ticks), total_start: s.cpu_ticks }
    }
    pub fn tick(&mut self) -> (ProcSample, f64) {
        let s = sample(self.pid);
        let now = Instant::now();
        let dt = now.duration_since(self.last.0).as_secs_f64().max(0.001);
        let pct = (s.cpu_ticks.saturating_sub(self.last.1)) as f64 / 100.0 / dt * 100.0;
        self.last = (now, s.cpu_ticks);
        (s, pct)
    }
    pub fn total_secs(&self) -> f64 {
        (self.last.1.saturating_sub(self.total_start)) as f64 / 100.0
    }
}
