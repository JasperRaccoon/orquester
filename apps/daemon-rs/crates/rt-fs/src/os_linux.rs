//! What `node:os` tells of the machine, from `/proc` and `/sys`.
use super::{Cpu, CpuTimes};

fn slurp(path: &str) -> Option<String> {
    std::fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}
/// `os.loadavg()`: over 1, 5 and 15 minutes.
pub fn loadavg() -> [f64; 3] {
    let text = slurp("/proc/loadavg").unwrap_or_default();
    let mut n = text.split(' ').map(|n| n.parse().unwrap_or(0.0));
    [(); 3].map(|()| n.next().unwrap_or(0.0))
}
/// `os.uptime()`, in seconds.
pub fn uptime() -> f64 {
    slurp("/proc/uptime").and_then(|t| t.split(' ').next()?.parse().ok()).unwrap_or(0.0)
}
fn meminfo(key: &str) -> i64 {
    let text = slurp("/proc/meminfo").unwrap_or_default();
    let line = text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(':'));
    line.and_then(|l| l.trim().split(' ').next()?.parse::<i64>().ok()).unwrap_or(0) * 1024
}
/// `os.totalmem()`, in bytes.
pub fn totalmem() -> i64 {
    meminfo("MemTotal")
}
/// `os.freemem()`, in bytes: what a new program could use.
pub fn freemem() -> i64 {
    meminfo("MemAvailable")
}

/// `os.cpus()`.
pub fn cpus() -> Vec<Cpu> {
    // SAFETY: sysconf only reads.
    let ms = 1000 / unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1);
    let mut out: Vec<(usize, Cpu)> = Vec::new();
    for line in slurp("/proc/stat").unwrap_or_default().lines() {
        let mut words = line.split_ascii_whitespace();
        let Some(index) = words.next().and_then(|w| w.strip_prefix("cpu")?.parse().ok()) else { continue };
        let n: Vec<i64> = words.map(|w| w.parse::<i64>().unwrap_or(0) * ms).collect();
        let at = |i: usize| n.get(i).copied().unwrap_or(0);
        let times = CpuTimes { user: at(0), nice: at(1), sys: at(2), idle: at(3), irq: at(5) };
        out.push((index, Cpu { model: "unknown".into(), speed: 0, times }));
    }
    let mut current = None;
    for line in slurp("/proc/cpuinfo").unwrap_or_default().lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        match key.trim() {
            "processor" => current = value.parse::<usize>().ok().and_then(|n| out.iter().position(|(i, _)| *i == n)),
            "model name" => {
                if let Some(i) = current {
                    out[i].1.model = value.to_owned();
                }
            }
            "cpu MHz" => {
                if let Some(i) = current {
                    out[i].1.speed = value.split('.').next().and_then(|v| v.parse().ok()).unwrap_or(0);
                }
            }
            _ => {}
        }
    }
    let speed = |n: usize| {
        let khz = slurp(&format!("/sys/devices/system/cpu/cpu{n}/cpufreq/scaling_cur_freq"))?;
        khz.trim().parse::<i64>().ok().map(|k| k / 1000)
    };
    let with_speed = |(n, cpu): (usize, Cpu)| Cpu { speed: speed(n).unwrap_or(cpu.speed), ..cpu };
    out.into_iter().map(with_speed).collect()
}

/// The CPU quota of this process's cgroup, in whole-CPU units.
fn cgroup_cpus() -> Option<f64> {
    let cgroup = slurp("/proc/self/cgroup")?;
    let number = |path: String| slurp(&path)?.trim().parse::<f64>().ok();
    if let Some(name) = cgroup.strip_prefix("0::/") {
        let dir = format!("/sys/fs/cgroup/{}", name.lines().next()?);
        slurp(&format!("{dir}/cgroup.controllers"))?;
        let max = slurp(&format!("{dir}/cpu.max"))?;
        let (quota, period) = max.trim().split_once(' ')?;
        let weight = number(format!("{dir}/cpu.weight"))?;
        let quota = if quota.starts_with("max") { f64::INFINITY } else { quota.parse().ok()? };
        return Some(quota / period.parse::<f64>().ok()? * (weight / 100.0));
    }
    let name = cgroup.lines().find_map(|l| l.split_once(":cpu,cpuacct:/").map(|(_, name)| name))?;
    let dir = format!("/sys/fs/cgroup/cpu,cpuacct/{name}");
    let quota = number(format!("{dir}/cpu.cfs_quota_us"))?;
    let period = number(format!("{dir}/cpu.cfs_period_us"))?;
    let shares = number(format!("{dir}/cpu.shares"))?;
    (quota > 0.0 && period > 0.0).then(|| quota / period * (shares / 1024.0))
}
/// `os.availableParallelism()`: the CPUs this process may run on, within its cgroup's quota.
pub fn available_parallelism() -> i64 {
    // SAFETY: the kernel fills a set of the size given.
    let count = unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut set) == 0 {
            i64::from(libc::CPU_COUNT(&set))
        } else {
            libc::sysconf(libc::_SC_NPROCESSORS_ONLN)
        }
    };
    match cgroup_cpus() {
        Some(quota) if quota < count as f64 => quota as i64,
        _ => count,
    }
    .max(1)
}
