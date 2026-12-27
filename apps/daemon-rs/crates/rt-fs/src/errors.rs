//! The error shapes `node:fs` and `node:os` share.
use rt_core::Error;
use rt_core::error::{errno_code, uv_message};

/// Where an `ERR_FS_…`/`ERR_SYSTEM_ERROR` came from: `{ code, message, syscall, path, dest, errno }`.
pub(crate) struct Context<'a> {
    /// As Node reports it: positive from `fs`, negative from `os`.
    pub errno: i32,
    /// `None`: libuv's text for the errno.
    pub message: Option<String>,
    pub syscall: &'a str,
    pub path: Option<&'a str>,
    pub dest: Option<&'a str>,
}
/// Node's `SystemError`: `prefix: syscall returned CODE (message) path => dest`.
pub(crate) fn node_system_error(key: &str, prefix: &str, c: Context) -> Error {
    let code = errno_code(c.errno.abs()).unwrap_or("UNKNOWN");
    let text = c.message.unwrap_or_else(|| uv_message(code).into());
    let mut message = format!("{prefix}: {} returned {code} ({text})", c.syscall);
    let mut info = serde_json::json!({ "errno": c.errno, "code": code, "message": text, "syscall": c.syscall });
    if let Some(p) = c.path {
        message.push_str(&format!(" {p}"));
        info["path"] = p.into();
    }
    if let Some(d) = c.dest {
        message.push_str(&format!(" => {d}"));
        info["dest"] = d.into();
    }
    let mut e = Error::node("SystemError", key, message).with_prop("info", info).with_prop("errno", c.errno).with_prop("syscall", c.syscall);
    if let Some(p) = c.path {
        e = e.with_prop("path", p);
    }
    if let Some(d) = c.dest {
        e = e.with_prop("dest", d);
    }
    e
}
/// `errno` after a call that failed.
pub(crate) fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}
/// Where this thread's `errno` is: for the calls whose failure only it tells.
pub(crate) fn errno_at() -> *mut i32 {
    // SAFETY: always valid, for the calling thread.
    #[cfg(target_os = "linux")]
    return unsafe { libc::__errno_location() };
    #[cfg(target_os = "macos")]
    return unsafe { libc::__error() };
}
