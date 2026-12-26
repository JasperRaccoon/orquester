//! Node's error constructors for processes and sockets (`internal/errors`).
use rt_core::error::{errno_code, uv_message};
use rt_core::Error;

/// `new ErrnoException(-errno, syscall)`: `kill ESRCH`, `spawn git ENOENT`, `write EPIPE`.
pub fn errno_exception(errno: i32, syscall: &str) -> Error {
    let code = errno_code(errno).unwrap_or("UNKNOWN");
    Error::new(format!("{syscall} {code}")).with_code(code).with_prop("errno", -errno).with_prop("syscall", syscall)
}
/// The same from an `io::Error` (`EIO` when it carries no errno).
pub fn io_exception(e: &std::io::Error, syscall: &str) -> Error {
    errno_exception(e.raw_os_error().unwrap_or(libc::EIO), syscall)
}
/// `new ExceptionWithHostPort(..)`: `connect ECONNREFUSED 127.0.0.1:80`, `connect ENOENT /x.sock`.
pub fn exception_with_host_port(errno: i32, syscall: &str, address: &str, port: Option<u16>) -> Error {
    let code = errno_code(errno).unwrap_or("UNKNOWN");
    with_address(Error::new(format!("{syscall} {code}{}", details(address, port))), errno, code, syscall, address, port)
}
/// `new UVExceptionWithHostPort(..)`: `listen EADDRINUSE: address already in use 127.0.0.1:80`.
pub fn uv_exception_with_host_port(errno: i32, syscall: &str, address: &str, port: Option<u16>) -> Error {
    let code = errno_code(errno).unwrap_or("UNKNOWN");
    let message = format!("{syscall} {code}: {}{}", uv_message(code), details(address, port));
    with_address(Error::new(message), errno, code, syscall, address, port)
}
fn details(address: &str, port: Option<u16>) -> String {
    match port.filter(|p| *p > 0) {
        Some(p) => format!(" {address}:{p}"),
        None if !address.is_empty() => format!(" {address}"),
        None => String::new(),
    }
}
fn with_address(e: Error, errno: i32, code: &str, syscall: &str, address: &str, port: Option<u16>) -> Error {
    let e = e.with_code(code).with_prop("errno", -errno).with_prop("syscall", syscall).with_prop("address", address);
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
/// `util.inspect(string)` for one line: single quotes unless the text holds one, control characters escaped.
pub(crate) fn inspect_string(s: &str) -> String {
    let quote = if !s.contains('\'') {
        '\''
    } else if !s.contains('"') {
        '"'
    } else if !s.contains('`') && !s.contains("${") {
        '`'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\u{b}' => out.push_str("\\x0B"),
            '\\' => out.push_str("\\\\"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || (0x7f..0xa0).contains(&(c as u32)) => out.push_str(&format!("\\x{:02X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}
