//! CPU and memory of celeiro and of its workerd processes, from `/proc`.
//! Empty off Linux. The machine's own CPU, memory and load are left to the
//! operator's node exporter: they are not celeiro's.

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
        let mut r = ProcessReport::default();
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
    }
}
