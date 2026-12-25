//! `node:os`.
use crate::errors::{Context, last_errno, node_system_error};
use indexmap::IndexMap;
use rt_core::{Error, Result, env};
use serde::{Deserialize, Serialize};
use std::ffi::{CStr, c_char};
use std::net::{Ipv4Addr, Ipv6Addr};

/// `os.EOL`.
pub const EOL: &str = "\n";
/// `os.devNull`.
pub const DEV_NULL: &str = "/dev/null";

/// `os.cpus()[n]`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Cpu {
    pub model: String,
    /// In MHz.
    pub speed: i64,
    pub times: CpuTimes,
}
/// Milliseconds since boot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuTimes {
    pub user: i64,
    pub nice: i64,
    pub sys: i64,
    pub idle: i64,
    pub irq: i64,
}
/// `os.userInfo()`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserInfo {
    pub uid: i64,
    pub gid: i64,
    pub username: String,
    pub homedir: String,
    pub shell: Option<String>,
}
/// One address of `os.networkInterfaces()[name]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkInterfaceInfo {
    pub address: String,
    pub netmask: String,
    /// `IPv4` or `IPv6`.
    pub family: String,
    pub mac: String,
    pub internal: bool,
    pub cidr: Option<String>,
    /// IPv6 only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scopeid: Option<i64>,
}

fn system_error(syscall: &str, errno: i32) -> Error {
    let context = Context { errno: -errno, message: None, syscall, path: None, dest: None };
    node_system_error("ERR_SYSTEM_ERROR", "A system error occurred", context)
}
fn text(c: &[c_char]) -> String {
    let bytes: Vec<u8> = c.iter().take_while(|c| **c != 0).map(|c| c.cast_unsigned()).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}
fn slurp(path: &str) -> Option<String> {
    std::fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// `os.homedir()`: `$HOME`, even when empty, else the password database.
pub fn homedir() -> String {
    env::get("HOME").or_else(|| user_info().ok().map(|u| u.homedir)).unwrap_or_default()
}
/// `os.tmpdir()`: the first non-empty of `$TMPDIR`, `$TMP`, `$TEMP`, without its last slash; else `/tmp`.
pub fn tmpdir() -> String {
    let mut dir = ["TMPDIR", "TMP", "TEMP"].into_iter().find_map(env::truthy).unwrap_or_else(|| "/tmp".into());
    if dir.len() > 1 && dir.ends_with('/') {
        dir.pop();
    }
    dir
}
/// `os.platform()` / `process.platform`: `linux`, `darwin`.
pub fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    }
}
/// `os.arch()` / `process.arch`: `x64`, `arm64`.
pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    }
}
fn uname() -> libc::utsname {
    // SAFETY: utsname is plain bytes, and the kernel fills in the one it is given.
    unsafe {
        let mut u: libc::utsname = std::mem::zeroed();
        libc::uname(&mut u);
        u
    }
}
/// `os.hostname()`.
pub fn hostname() -> String {
    text(&uname().nodename)
}
/// `os.type()`: `Linux`.
pub fn type_() -> String {
    text(&uname().sysname)
}
/// `os.release()`.
pub fn release() -> String {
    text(&uname().release)
}
/// `os.version()`.
pub fn version() -> String {
    text(&uname().version)
}
/// `os.machine()`: `x86_64`.
pub fn machine() -> String {
    text(&uname().machine)
}
/// `os.endianness()`.
pub fn endianness() -> &'static str {
    if cfg!(target_endian = "big") { "BE" } else { "LE" }
}

/// `os.userInfo()`: the password entry of the effective user; Err when there is none.
pub fn user_info() -> Result<UserInfo> {
    // SAFETY: getpwuid_r writes into the buffers given with their sizes, and `found` points into them.
    unsafe {
        let uid = libc::geteuid();
        let mut buffer: Vec<c_char> = vec![0; 2048];
        loop {
            let mut entry: libc::passwd = std::mem::zeroed();
            let mut found = std::ptr::null_mut();
            let rc = libc::getpwuid_r(uid, &mut entry, buffer.as_mut_ptr(), buffer.len(), &mut found);
            if rc == libc::ERANGE {
                buffer.resize(buffer.len() * 2, 0);
                continue;
            }
            if rc != 0 || found.is_null() {
                return Err(system_error("uv_os_get_passwd", if rc != 0 { rc } else { libc::ENOENT }));
            }
            let text = |p: *const c_char| (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned());
            return Ok(UserInfo {
                uid: entry.pw_uid.into(),
                gid: entry.pw_gid.into(),
                username: text(entry.pw_name).unwrap_or_default(),
                homedir: text(entry.pw_dir).unwrap_or_default(),
                shell: text(entry.pw_shell),
            });
        }
    }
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

/// `os.getPriority(pid)`; pid 0 is this process.
pub fn get_priority(pid: i64) -> Result<i64> {
    // SAFETY: getpriority may return -1 as a value, so only errno tells an error apart.
    unsafe {
        *libc::__errno_location() = 0;
        let priority = libc::getpriority(libc::PRIO_PROCESS, pid as libc::id_t);
        match *libc::__errno_location() {
            0 => Ok(priority.into()),
            errno => Err(system_error("uv_os_getpriority", errno)),
        }
    }
}
/// `os.setPriority(pid, priority)`.
pub fn set_priority(pid: i64, priority: i64) -> Result<()> {
    // SAFETY: plain system call.
    match unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, priority as i32) } {
        0 => Ok(()),
        _ => Err(system_error("uv_os_setpriority", last_errno())),
    }
}

/// `address/prefix`; `None` when the mask has holes.
fn cidr(address: &str, mask: &[u8]) -> Option<String> {
    let ones: u32 = mask.iter().map(|b| b.count_ones()).sum();
    let leading: u32 = mask.iter().position(|b| *b != 0xff).map_or(mask.len() as u32 * 8, |i| i as u32 * 8 + mask[i].leading_ones());
    (ones == leading).then(|| format!("{address}/{ones}"))
}
/// `os.networkInterfaces()`: the addresses of every interface that is up.
pub fn network_interfaces() -> IndexMap<String, Vec<NetworkInterfaceInfo>> {
    let mut out: IndexMap<String, Vec<NetworkInterfaceInfo>> = IndexMap::new();
    let mut macs: Vec<(String, String)> = Vec::new();
    // SAFETY: the list getifaddrs made is walked until its null end and freed once; every address is read as the
    // type its family says it is.
    unsafe {
        let mut list = std::ptr::null_mut();
        if libc::getifaddrs(&mut list) != 0 {
            return out;
        }
        let mut next = list;
        while let Some(entry) = next.as_ref() {
            next = entry.ifa_next;
            let up = (libc::IFF_UP | libc::IFF_RUNNING) as u32;
            if entry.ifa_flags & up != up || entry.ifa_addr.is_null() {
                continue;
            }
            let name = CStr::from_ptr(entry.ifa_name).to_string_lossy().into_owned();
            let mut info = NetworkInterfaceInfo {
                address: String::new(),
                netmask: String::new(),
                family: "IPv4".into(),
                mac: "00:00:00:00:00:00".into(),
                internal: entry.ifa_flags & libc::IFF_LOOPBACK as u32 != 0,
                cidr: None,
                scopeid: None,
            };
            match i32::from((*entry.ifa_addr).sa_family) {
                libc::AF_PACKET => {
                    let addr = &*entry.ifa_addr.cast::<libc::sockaddr_ll>();
                    let mac: Vec<String> = addr.sll_addr[..6].iter().map(|b| format!("{b:02x}")).collect();
                    macs.push((name, mac.join(":")));
                    continue;
                }
                libc::AF_INET => {
                    let bytes = |a: *mut libc::sockaddr| (*a.cast::<libc::sockaddr_in>()).sin_addr.s_addr.to_ne_bytes();
                    let mask = if entry.ifa_netmask.is_null() { [0; 4] } else { bytes(entry.ifa_netmask) };
                    info.address = Ipv4Addr::from(bytes(entry.ifa_addr)).to_string();
                    info.netmask = Ipv4Addr::from(mask).to_string();
                    info.cidr = cidr(&info.address, &mask);
                }
                libc::AF_INET6 => {
                    let bytes = |a: *mut libc::sockaddr| (*a.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr;
                    let mask = if entry.ifa_netmask.is_null() { [0; 16] } else { bytes(entry.ifa_netmask) };
                    info.family = "IPv6".into();
                    info.address = Ipv6Addr::from(bytes(entry.ifa_addr)).to_string();
                    info.netmask = Ipv6Addr::from(mask).to_string();
                    info.cidr = cidr(&info.address, &mask);
                    info.scopeid = Some((*entry.ifa_addr.cast::<libc::sockaddr_in6>()).sin6_scope_id.into());
                }
                _ => continue,
            }
            out.entry(name).or_default().push(info);
        }
        libc::freeifaddrs(list);
    }
    for (name, mac) in macs {
        // An alias (`eth0:1`) has the address of its interface.
        for (_, list) in out.iter_mut().filter(|(n, _)| n.split(':').next() == Some(&name)) {
            list.iter_mut().for_each(|i| i.mac.clone_from(&mac));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(vars: &[(&str, &str)]) -> (String, String) {
        ["HOME", "TMPDIR", "TMP", "TEMP", "TEMPDIR"].into_iter().for_each(env::delete);
        vars.iter().for_each(|(k, v)| env::set(*k, *v));
        (homedir(), tmpdir())
    }

    #[test]
    fn the_environment_decides_home_and_temp() {
        let passwd = user_info().unwrap().homedir;
        assert_eq!(with(&[("HOME", "/a/"), ("TMPDIR", "/t/")]), ("/a/".into(), "/t".into()));
        assert_eq!(with(&[("HOME", ""), ("TMPDIR", ""), ("TMP", "/x")]), (String::new(), "/x".into()));
        assert_eq!(with(&[("TEMP", "/y//")]), (passwd.clone(), "/y/".into()));
        assert_eq!(with(&[("TMPDIR", "/")]).1, "/");
        assert_eq!(with(&[("TEMPDIR", "/z")]).1, "/tmp");
    }
    #[test]
    fn a_missing_process_has_no_priority() {
        let e = get_priority(999_999_999).unwrap_err();
        assert_eq!(e.to_string(), "SystemError [ERR_SYSTEM_ERROR]: A system error occurred: uv_os_getpriority returned ESRCH (no such process)");
        assert_eq!(e.prop("errno"), Some(&(-3).into()));
        assert_eq!(e.prop("info").unwrap()["syscall"], "uv_os_getpriority");
        assert!(get_priority(0).is_ok());
    }
    #[test]
    fn a_mask_with_holes_has_no_cidr() {
        assert_eq!(cidr("a", &[255, 255, 240, 0]).as_deref(), Some("a/20"));
        assert_eq!(cidr("a", &[0, 0, 0, 0]).as_deref(), Some("a/0"));
        assert_eq!(cidr("a", &[255, 0, 255, 0]), None);
    }
    #[test]
    fn this_machine_is_described() {
        assert!(cpus().iter().all(|c| c.times.idle > 0));
        assert!((1..=cpus().len() as i64).contains(&available_parallelism()));
        assert!(totalmem() > freemem() && freemem() > 0 && uptime() > 0.0);
        let lo = network_interfaces().into_values().flatten().find(|i| i.internal).unwrap();
        assert_eq!(lo.cidr.as_deref(), Some("127.0.0.1/8"));
    }
}
