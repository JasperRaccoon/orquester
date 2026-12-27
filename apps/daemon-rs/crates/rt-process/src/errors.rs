//! Node's error constructors for processes and sockets (`internal/errors`).
use rt_core::error::{errno_code, uv_message};
use rt_core::Error;
use rt_core::inspect::inspect_string;

/// `new ErrnoException(-errno, syscall)`: `kill ESRCH`, `spawn git ENOENT`, `write EPIPE`.
pub fn errno_exception(errno: i32, syscall: &str) -> Error {
    let code = errno_code(errno).unwrap_or("UNKNOWN");
    Error::new(format!("{syscall} {code}")).with_prop("errno", -errno).with_code(code).with_prop("syscall", syscall)
}
/// The same from an `io::Error` (`EIO` when it carries no errno).
pub fn io_exception(e: &std::io::Error, syscall: &str) -> Error {
    errno_exception(e.raw_os_error().unwrap_or(libc::EIO), syscall)
}
/// `new ExceptionWithHostPort(..)`: `connect ECONNREFUSED 127.0.0.1:80`, `connect ENOENT /x.sock`.
pub fn exception_with_host_port(errno: i32, syscall: &str, address: &str, port: Option<u16>) -> Error {
    let code = errno_code(errno).unwrap_or("UNKNOWN");
    let e = Error::new(format!("{syscall} {code}{}", details(address, port))).with_prop("errno", -errno).with_code(code);
    with_address(e, syscall, address, port)
}
/// `new UVExceptionWithHostPort(..)`: `listen EADDRINUSE: address already in use 127.0.0.1:80`.
pub fn uv_exception_with_host_port(errno: i32, syscall: &str, address: &str, port: Option<u16>) -> Error {
    let code = errno_code(errno).unwrap_or("UNKNOWN");
    let message = format!("{syscall} {code}: {}{}", uv_message(code), details(address, port));
    with_address(Error::new(message).with_code(code).with_prop("errno", -errno), syscall, address, port)
}
fn details(address: &str, port: Option<u16>) -> String {
    match port.filter(|p| *p > 0) {
        Some(p) => format!(" {address}:{p}"),
        None if !address.is_empty() => format!(" {address}"),
        None => String::new(),
    }
}
fn with_address(e: Error, syscall: &str, address: &str, port: Option<u16>) -> Error {
    let e = e.with_prop("syscall", syscall).with_prop("address", address);
    match port.filter(|p| *p > 0) {
        Some(p) => e.with_prop("port", p),
        None => e,
    }
}
/// An error of Node's own; with an `ERR_*` code `String(error)` shows the code, as a `NodeError`'s does.
pub fn coded(name: &'static str, code: &str, message: impl Into<String>) -> Error {
    if code.starts_with("ERR_") { Error::node(name, code, message) } else { Error::named(name, message).with_code(code) }
}
/// `ERR_UNKNOWN_SIGNAL`.
pub fn unknown_signal(name: &str) -> Error {
    coded("TypeError", "ERR_UNKNOWN_SIGNAL", format!("Unknown signal: {name}"))
}
/// `ERR_INVALID_ARG_VALUE` for a string argument, quoted as `util.inspect` does.
pub fn invalid_arg_value(name: &str, value: &str, reason: &str) -> Error {
    let kind = if name.contains('.') { "property" } else { "argument" };
    let mut shown = inspect_string(value);
    // Node cuts the inspected text at 128 UTF-16 units.
    let units: Vec<u16> = shown.encode_utf16().collect();
    if units.len() > 128 {
        shown = format!("{}...", String::from_utf16_lossy(&units[..128]));
    }
    coded("TypeError", "ERR_INVALID_ARG_VALUE", format!("The {kind} '{name}' {reason}. Received {shown}"))
}
