//! The node's resources from `/proc`: CPU and memory of celeiro and of its
//! workerd processes, and the machine's CPU, memory and load. Empty off Linux.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ProcessReport {
    /// CPU seconds used by celeiro itself.
    pub celeiro_cpu_s: f64,
    pub celeiro_rss_bytes: u64,
    /// CPU seconds used by every workerd celeiro has run, exited ones included.
    pub workerd_cpu_s: f64,
    /// Resident memory of the running workerd processes (two during a swap).
    pub workerd_rss_bytes: u64,
    pub workerd_processes: u64,
    pub machine_cpus: u64,
    /// The machine's CPU time, all cores, since boot.
    pub machine_cpu_busy_s: f64,
    pub machine_cpu_idle_s: f64,
    pub machine_memory_total_bytes: u64,
    pub machine_memory_available_bytes: u64,
    pub machine_load1: f64,
}

/// Keeps the CPU time of workerd processes that have exited, so the total
/// only grows.
#[derive(Default)]
pub struct ProcessSampler {
    seen: HashMap<u32, f64>,
    exited_cpu_s: f64,
}

impl ProcessSampler {
    pub fn sample(&mut self) -> ProcessReport {
        let mut r = ProcessReport {
            machine_cpus: std::thread::available_parallelism()
                .map(|n| n.get() as u64)
                .unwrap_or(0),
            ..Default::default()
        };
        if !cfg!(target_os = "linux") {
            return r;
        }
        let tick = ticks_per_second();
        let page = page_size();
        let me = std::process::id();
        if let Some(s) = stat(me) {
            r.celeiro_cpu_s = s.cpu_ticks / tick;
            r.celeiro_rss_bytes = s.rss_pages * page;
        }

        let mut now = HashMap::new();
        if let Ok(dir) = std::fs::read_dir("/proc") {
            for e in dir.flatten() {
                let Some(pid) = e.file_name().to_str().and_then(|p| p.parse::<u32>().ok()) else {
                    continue;
                };
                if let Some(s) = stat(pid).filter(|s| s.ppid == me && s.comm == "workerd") {
                    now.insert(pid, s.cpu_ticks / tick);
                    r.workerd_rss_bytes += s.rss_pages * page;
                    r.workerd_processes += 1;
                }
            }
        }
        for (pid, cpu) in &self.seen {
            if !now.contains_key(pid) {
                self.exited_cpu_s += cpu;
            }
        }
        r.workerd_cpu_s = self.exited_cpu_s + now.values().sum::<f64>();
        self.seen = now;

        if let Ok(s) = std::fs::read_to_string("/proc/stat")
            && let Some(cpu) = s.lines().next().filter(|l| l.starts_with("cpu "))
        {
            let v: Vec<f64> = cpu
                .split_whitespace()
                .skip(1)
                .filter_map(|x| x.parse().ok())
                .collect();
            // user nice system idle iowait irq softirq steal …
            let idle = v.get(3).copied().unwrap_or(0.0) + v.get(4).copied().unwrap_or(0.0);
            let total: f64 = v.iter().take(8).sum();
            r.machine_cpu_idle_s = idle / tick;
            r.machine_cpu_busy_s = (total - idle) / tick;
        }
        if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
            for l in s.lines() {
                let kb = |l: &str| {
                    l.split_whitespace()
                        .nth(1)
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(0)
                        * 1024
                };
                if l.starts_with("MemTotal:") {
                    r.machine_memory_total_bytes = kb(l);
                } else if l.starts_with("MemAvailable:") {
                    r.machine_memory_available_bytes = kb(l);
                }
            }
        }
        if let Ok(s) = std::fs::read_to_string("/proc/loadavg") {
            r.machine_load1 = s
                .split_whitespace()
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.0);
        }
        r
    }
}

struct Stat {
    comm: String,
    ppid: u32,
    cpu_ticks: f64,
    rss_pages: u64,
}

fn stat(pid: u32) -> Option<Stat> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // comm is in parentheses and may contain spaces; fields follow the last ')'.
    let (open, close) = (s.find('(')?, s.rfind(')')?);
    let comm = s[open + 1..close].to_string();
    let f: Vec<&str> = s[close + 2..].split_whitespace().collect();
    // After comm: state(0) ppid(1) … utime(11) stime(12) … rss(21)
    let n = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    Some(Stat {
        comm,
        ppid: n(1) as u32,
        cpu_ticks: n(11) + n(12),
        rss_pages: n(21) as u64,
    })
}

fn ticks_per_second() -> f64 {
    #[cfg(unix)]
    {
        let t = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if t > 0 {
            return t as f64;
        }
    }
    100.0
}

fn page_size() -> u64 {
    #[cfg(unix)]
    {
        let p = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if p > 0 {
            return p as u64;
        }
    }
    4096
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn samples_this_process() {
        let r = ProcessSampler::default().sample();
        assert!(r.celeiro_rss_bytes > 0);
        assert!(r.machine_memory_total_bytes >= r.machine_memory_available_bytes);
        assert!(r.machine_cpus > 0);
    }
}
