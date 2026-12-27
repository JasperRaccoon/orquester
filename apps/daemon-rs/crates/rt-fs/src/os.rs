//! `node:os`.
use crate::errors::{Context, errno_at, last_errno, node_system_error};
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

#[cfg(target_os = "linux")]
#[path = "os_linux.rs"]
mod machine;
#[cfg(target_os = "macos")]
#[path = "os_macos.rs"]
mod machine;
pub use machine::{available_parallelism, cpus, freemem, loadavg, totalmem, uptime};

/// `os.getPriority(pid)`; pid 0 is this process.
pub fn get_priority(pid: i64) -> Result<i64> {
    // SAFETY: getpriority may return -1 as a value, so only errno tells an error apart.
    unsafe {
        *errno_at() = 0;
        let priority = libc::getpriority(libc::PRIO_PROCESS, pid as libc::id_t);
        match *errno_at() {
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
                #[cfg(target_os = "linux")]
                libc::AF_PACKET => {
                    let addr = &*entry.ifa_addr.cast::<libc::sockaddr_ll>();
                    let mac: Vec<String> = addr.sll_addr[..6].iter().map(|b| format!("{b:02x}")).collect();
                    macs.push((name, mac.join(":")));
                    continue;
                }
                #[cfg(target_os = "macos")]
                libc::AF_LINK => {
                    let addr = entry.ifa_addr.cast::<libc::sockaddr_dl>();
                    // `lo0` and tunnels have none.
                    if (*addr).sdl_alen < 6 {
                        continue;
                    }
                    // It follows the interface's name, together maybe longer than the declared 12 bytes.
                    let data = (&raw const (*addr).sdl_data).cast::<u8>().add(usize::from((*addr).sdl_nlen));
                    let mac: Vec<String> = (0..6).map(|i| format!("{:02x}", *data.add(i))).collect();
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
