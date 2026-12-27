//! The JS thrown value. Cheap to clone (JS errors are shared references), `Send + Sync` so a
//! blocking task can return one.
use crate::inspect::inspect_error;
use serde_json::{Map, Value};
use std::any::Any;
use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A TS `class FooError extends Error`. The struct holds the class's own fields.
pub trait ErrorClass: Any + Send + Sync {
    /// `error.name`.
    fn name(&self) -> Cow<'static, str>;
    /// `error.message`.
    fn message(&self) -> String;
    /// `error.code`, when the class has one.
    fn code(&self) -> Option<String> {
        None
    }
    /// `error.cause`.
    fn cause(&self) -> Option<Error> {
        None
    }
    /// Whether the class has `toString() { return this.message; }`, as zod's errors do.
    fn prints_message(&self) -> bool {
        false
    }
    /// Whether it is one of Node's own `ERR_…` errors with more fields: see [`Error::node`].
    fn is_node(&self) -> bool {
        false
    }
    /// The parent class's part, for `class FooError extends BarError`: `downcast_ref::<BarError>()` finds it (`instanceof` holds for both).
    fn base(&self) -> Option<&dyn ErrorClass> {
        None
    }
    /// Other own enumerable properties a reader may look at untyped (`statusCode`, `details`, …).
    fn props(&self) -> Map<String, Value> {
        Map::new()
    }
    /// `error.constructor.name`, for a class whose errors keep another `name` (its parent's, or `Error`).
    fn class_name(&self) -> Cow<'static, str> {
        self.name()
    }
    /// The class's own enumerable keys, as `Object.keys(error)` has them: its fields in the order they are declared (a
    /// constructor's `readonly x` first), then `name` where the constructor sets it. One that is neither in [`props`](Self::props)
    /// nor [`code`](Self::code) nor [`cause`](Self::cause) is `undefined`; `f()` is a function. Consoles and request logs print
    /// these. Empty: `code`, the `props`, `name`.
    fn own_keys(&self) -> &'static [&'static str] {
        &[]
    }
}

/// The names JavaScript's own errors get from their prototype: no property of the error itself.
const INHERITED_NAMES: [&str; 11] = [
    "Error", "TypeError", "RangeError", "SyntaxError", "ReferenceError", "URIError", "EvalError", "AggregateError", "AbortError", "AssertionError",
    "SystemError",
];

/// The value of an own property of an error.
#[derive(Clone, Debug)]
pub enum Own<'a> {
    Undefined,
    Function,
    Error(&'a Error),
    Errors(&'a [Error]),
    Value(Cow<'a, Value>),
}

#[derive(Clone)]
pub struct Error(Arc<Inner>);

/// Set on the error itself: whoever holds it sees it.
#[derive(Default)]
struct Mark(AtomicBool);
impl Clone for Mark {
    fn clone(&self) -> Self {
        Self(self.0.load(Relaxed).into())
    }
}

#[derive(Clone)]
struct Inner {
    name: Cow<'static, str>,
    message: String,
    code: Option<String>,
    /// How many `props` were there before the `code`.
    code_at: usize,
    /// `String(error)` shows the code.
    node: bool,
    /// So does the first line of `error.stack`: a `NodeError` (`ERR_…`).
    stack_code: bool,
    /// The constructor's name, when it is not `name`.
    class: Option<Cow<'static, str>>,
    /// `code`, `name` and `props` are read from the prototype.
    inherited: bool,
    /// Its stack has no frame.
    frameless: Mark,
    /// `errors` of an `AggregateError`.
    errors: Option<Vec<Error>>,
    /// `String(error)` is the message alone.
    bare: bool,
    cause: Option<Error>,
    props: Map<String, Value>,
    payload: Option<Arc<dyn ErrorClass>>,
}

impl Error {
    /// `new Error(message)`.
    pub fn new(message: impl Into<String>) -> Self {
        Self::named("Error", message)
    }
    /// `new TypeError(..)`, `new RangeError(..)`, or any error known only by its name.
    pub fn named(name: impl Into<Cow<'static, str>>, message: impl Into<String>) -> Self {
        Self(Arc::new(Inner {
            name: name.into(),
            message: message.into(),
            code: None,
            code_at: 0,
            node: false,
            stack_code: false,
            class: None,
            inherited: false,
            frameless: Mark::default(),
            errors: None,
            bare: false,
            cause: None,
            props: Map::new(),
            payload: None,
        }))
    }
    pub fn type_error(message: impl Into<String>) -> Self {
        Self::named("TypeError", message)
    }
    pub fn range_error(message: impl Into<String>) -> Self {
        Self::named("RangeError", message)
    }
    /// `Object.assign(new Error(message), { code })`, and every Node system error (whose `errno` comes before the `code`).
    pub fn with_code(self, code: impl Into<String>) -> Self {
        self.edit(|i| {
            if i.code.is_none() {
                i.code_at = i.props.len();
            }
            i.code = Some(code.into());
        })
    }
    /// One of Node's own `ERR_…` errors: `String(error)` is `Name [CODE]: message`.
    pub fn node(name: impl Into<Cow<'static, str>>, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::named(name, message).with_code(code).edit(|i| (i.node, i.stack_code) = (true, true))
    }
    /// A class whose `toString()` is `Name [CODE]: message` (`@fastify/error`): unlike in [`node`](Self::node)'s, the stack is without the code.
    pub fn code_in_string(self) -> Self {
        self.edit(|i| i.node = true)
    }
    /// `new DOMException(message, name)`.
    pub fn dom_exception(name: &'static str, message: impl Into<String>) -> Self {
        Self::named(name, message).edit(|i| i.class = Some("DOMException".into())).inherited()
    }
    /// What it carries is on its prototype or not enumerable (`http-errors`): no own property of it is seen.
    pub fn inherited(self) -> Self {
        self.edit(|i| i.inherited = true)
    }
    /// Made where no JavaScript runs, by an `fs` call that takes a callback (file streams have those): consoles print it in brackets.
    pub fn frameless(self) -> Self {
        self.drop_frames();
        self
    }
    /// `Error.captureStackTrace(error, f)` where no `f` runs, as Node's `fetch` does to what it rejects with, be it the reason of a signal.
    pub fn drop_frames(&self) {
        self.0.frameless.0.store(true, Relaxed);
    }
    /// `new AggregateError(errors, message)`.
    pub fn aggregate(errors: Vec<Error>, message: impl Into<String>) -> Self {
        Self::named("AggregateError", message).edit(|i| i.errors = Some(errors))
    }
    pub fn with_cause(self, cause: Error) -> Self {
        self.edit(|i| i.cause = Some(cause))
    }
    pub fn with_prop(self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.edit(|i| {
            i.props.insert(key.into(), value.into());
        })
    }
    pub fn with_message(self, message: impl Into<String>) -> Self {
        self.edit(|i| i.message = message.into())
    }
    fn edit(mut self, f: impl FnOnce(&mut Inner)) -> Self {
        f(Arc::make_mut(&mut self.0));
        self
    }
    pub fn name(&self) -> &str {
        &self.0.name
    }
    pub fn message(&self) -> &str {
        &self.0.message
    }
    pub fn code(&self) -> Option<&str> {
        self.0.code.as_deref()
    }
    pub fn cause(&self) -> Option<&Error> {
        self.0.cause.as_ref()
    }
    pub fn prop(&self, key: &str) -> Option<&Value> {
        self.0.props.get(key)
    }
    pub fn props(&self) -> &Map<String, Value> {
        &self.0.props
    }
    /// `error.errors` of an `AggregateError`.
    pub fn errors(&self) -> Option<&[Error]> {
        self.0.errors.as_deref()
    }
    /// What an [`inherited`](Self::inherited) error carries: `for (key in error)` finds it.
    pub fn prototype(&self) -> Option<&Map<String, Value>> {
        self.0.inherited.then_some(&self.0.props)
    }
    /// Whether it was made by [`node`](Self::node).
    pub fn is_node(&self) -> bool {
        self.0.stack_code
    }
    /// Whether it is [`frameless`](Self::frameless).
    pub fn is_frameless(&self) -> bool {
        self.0.frameless.0.load(Relaxed)
    }
    /// `error.constructor.name`.
    pub fn class_name(&self) -> Cow<'_, str> {
        self.0.payload.as_ref().map(|p| p.class_name()).or_else(|| self.0.class.clone()).unwrap_or_else(|| Cow::Borrowed(self.name()))
    }
    /// The first line (as many as the message has) of `error.stack`.
    pub fn head(&self) -> String {
        let i = &*self.0;
        match (&i.name, &i.message, &i.code) {
            (n, m, Some(code)) if i.stack_code || i.errors.is_some() && m.is_empty() => format!("{n} [{code}]: {m}"),
            (n, m, _) if n.is_empty() => m.clone(),
            (n, m, _) if m.is_empty() => n.to_string(),
            (n, m, _) => format!("{n}: {m}"),
        }
    }
    /// `Object.entries(error)`: its own enumerable properties, in their order.
    pub fn own(&self) -> Vec<(&str, Own<'_>)> {
        let i = &*self.0;
        let value = |v: Value| Own::Value(Cow::Owned(v));
        let mut own: Vec<(&str, Own<'_>)> = vec![];
        if i.inherited {
            return own;
        }
        let keys = i.payload.as_ref().map_or(&[][..], |p| p.own_keys());
        for key in keys {
            let found = match *key {
                "name" => value(i.name.as_ref().into()),
                key if key.ends_with("()") => Own::Function,
                key => match (i.props.get(key), &i.code, &i.cause) {
                    (Some(v), ..) => Own::Value(Cow::Borrowed(v)),
                    (None, Some(code), _) if key == "code" => value(code.as_str().into()),
                    (None, _, Some(cause)) if key == "cause" => Own::Error(cause),
                    _ => Own::Undefined,
                },
            };
            own.push((key.trim_end_matches("()"), found));
        }
        let first = own.len();
        own.extend(i.props.iter().filter(|(key, _)| !keys.contains(&key.as_str())).map(|(key, v)| (key.as_str(), Own::Value(Cow::Borrowed(v)))));
        if let Some(code) = i.code.as_ref().filter(|_| !keys.contains(&"code") && !i.props.contains_key("code")) {
            own.insert((first + i.code_at).min(own.len()), ("code", value(code.as_str().into())));
        }
        if keys.is_empty() && !INHERITED_NAMES.contains(&self.name()) && !i.props.contains_key("name") {
            own.push(("name", value(self.name().into())));
        }
        own
    }
    /// `error instanceof T`, with its fields; a subclass's [`ErrorClass::base`] counts.
    pub fn downcast_ref<T: ErrorClass>(&self) -> Option<&T> {
        let mut class: &dyn ErrorClass = self.0.payload.as_deref()?;
        loop {
            if let Some(found) = (class as &dyn Any).downcast_ref::<T>() {
                return Some(found);
            }
            class = class.base()?;
        }
    }
    pub fn is<T: ErrorClass>(&self) -> bool {
        self.downcast_ref::<T>().is_some()
    }
    /// `a === b` for thrown values.
    pub fn same(&self, other: &Error) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T: ErrorClass> From<T> for Error {
    fn from(class: T) -> Self {
        let props = class.props();
        Self(Arc::new(Inner {
            name: class.name(),
            message: class.message(),
            code: class.code(),
            // Of a system error that got more fields.
            code_at: usize::from(props.keys().next().is_some_and(|key| key == "errno")),
            node: class.is_node(),
            stack_code: class.is_node(),
            class: None,
            inherited: false,
            frameless: Mark::default(),
            errors: None,
            bare: class.prints_message(),
            cause: class.cause(),
            props,
            payload: Some(Arc::new(class)),
        }))
    }
}

/// `String(error)`: `Name: message`, the name alone, or what the class's `toString` gives.
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let (true, Some(code)) = (self.0.node, &self.0.code) {
            return write!(f, "{} [{code}]: {}", self.0.name, self.0.message);
        }
        match (self.0.name.as_ref(), self.0.message.as_str()) {
            (_, m) if self.0.bare => f.write_str(m),
            ("", m) => f.write_str(m),
            (n, "") => f.write_str(n),
            (n, m) => write!(f, "{n}: {m}"),
        }
    }
}

/// As `console.error("…", error)` prints it: [`inspect_error`].
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&inspect_error(self))
    }
}

/// Node's code for an errno (`ENOENT`), or `None` for one it does not name.
pub fn errno_code(errno: i32) -> Option<&'static str> {
    Some(match errno {
        libc::EPERM => "EPERM",
        libc::ENOENT => "ENOENT",
        libc::ESRCH => "ESRCH",
        libc::EINTR => "EINTR",
        libc::EIO => "EIO",
        libc::ENXIO => "ENXIO",
        libc::E2BIG => "E2BIG",
        libc::EBADF => "EBADF",
        libc::EAGAIN => "EAGAIN",
        libc::ENOMEM => "ENOMEM",
        libc::EACCES => "EACCES",
        libc::EFAULT => "EFAULT",
        libc::EBUSY => "EBUSY",
        libc::EEXIST => "EEXIST",
        libc::EXDEV => "EXDEV",
        libc::ENODEV => "ENODEV",
        libc::ENOTDIR => "ENOTDIR",
        libc::EISDIR => "EISDIR",
        libc::EINVAL => "EINVAL",
        libc::ENFILE => "ENFILE",
        libc::EMFILE => "EMFILE",
        libc::ENOTTY => "ENOTTY",
        libc::ETXTBSY => "ETXTBSY",
        libc::EFBIG => "EFBIG",
        libc::ENOSPC => "ENOSPC",
        libc::ESPIPE => "ESPIPE",
        libc::EROFS => "EROFS",
        libc::EMLINK => "EMLINK",
        libc::EPIPE => "EPIPE",
        libc::ENAMETOOLONG => "ENAMETOOLONG",
        libc::ENOSYS => "ENOSYS",
        libc::ENOTEMPTY => "ENOTEMPTY",
        libc::ELOOP => "ELOOP",
        libc::EPROTO => "EPROTO",
        libc::ENOTSOCK => "ENOTSOCK",
        libc::EDESTADDRREQ => "EDESTADDRREQ",
        libc::EMSGSIZE => "EMSGSIZE",
        libc::EADDRINUSE => "EADDRINUSE",
        libc::EADDRNOTAVAIL => "EADDRNOTAVAIL",
        libc::ENETDOWN => "ENETDOWN",
        libc::ENETUNREACH => "ENETUNREACH",
        libc::ECONNABORTED => "ECONNABORTED",
        libc::ECONNRESET => "ECONNRESET",
        libc::ENOBUFS => "ENOBUFS",
        libc::EISCONN => "EISCONN",
        libc::ENOTCONN => "ENOTCONN",
        libc::ETIMEDOUT => "ETIMEDOUT",
        libc::ECONNREFUSED => "ECONNREFUSED",
        libc::EHOSTDOWN => "EHOSTDOWN",
        libc::EHOSTUNREACH => "EHOSTUNREACH",
        libc::EALREADY => "EALREADY",
        libc::EDQUOT => "EDQUOT",
        libc::ENOTSUP => "ENOTSUP",
        libc::EAFNOSUPPORT => "EAFNOSUPPORT",
        libc::ECANCELED => "ECANCELED",
        #[cfg(target_os = "linux")]
        libc::ENONET => "ENONET",
        libc::ENOPROTOOPT => "ENOPROTOOPT",
        libc::EOVERFLOW => "EOVERFLOW",
        libc::EPROTONOSUPPORT => "EPROTONOSUPPORT",
        libc::EPROTOTYPE => "EPROTOTYPE",
        libc::ERANGE => "ERANGE",
        libc::ESHUTDOWN => "ESHUTDOWN",
        #[cfg(target_os = "linux")]
        libc::EREMOTEIO => "EREMOTEIO",
        libc::EILSEQ => "EILSEQ",
        libc::ESOCKTNOSUPPORT => "ESOCKTNOSUPPORT",
        libc::ENODATA => "ENODATA",
        #[cfg(target_os = "linux")]
        libc::EUNATCH => "EUNATCH",
        libc::ENOEXEC => "ENOEXEC",
        #[cfg(target_os = "macos")]
        libc::EFTYPE => "EFTYPE",
        _ => return None,
    })
}

/// libuv's text for a code (`uv_strerror`), as Node prints it.
pub fn uv_message(code: &str) -> &'static str {
    match code {
        "EPERM" => "operation not permitted",
        "ENOENT" => "no such file or directory",
        "ESRCH" => "no such process",
        "EINTR" => "interrupted system call",
        "EIO" => "i/o error",
        "ENXIO" => "no such device or address",
        "E2BIG" => "argument list too long",
        "EBADF" => "bad file descriptor",
        "EAGAIN" => "resource temporarily unavailable",
        "ENOMEM" => "not enough memory",
        "EACCES" => "permission denied",
        "EFAULT" => "bad address in system call argument",
        "EBUSY" => "resource busy or locked",
        "EEXIST" => "file already exists",
        "EXDEV" => "cross-device link not permitted",
        "ENODEV" => "no such device",
        "ENOTDIR" => "not a directory",
        "EISDIR" => "illegal operation on a directory",
        "EINVAL" => "invalid argument",
        "ENFILE" => "file table overflow",
        "EMFILE" => "too many open files",
        "ENOTTY" => "inappropriate ioctl for device",
        "ETXTBSY" => "text file is busy",
        "EFBIG" => "file too large",
        "ENOSPC" => "no space left on device",
        "ESPIPE" => "invalid seek",
        "EROFS" => "read-only file system",
        "EMLINK" => "too many links",
        "EPIPE" => "broken pipe",
        "ENAMETOOLONG" => "name too long",
        "ENOSYS" => "function not implemented",
        "ENOTEMPTY" => "directory not empty",
        "ELOOP" => "too many symbolic links encountered",
        "EPROTO" => "protocol error",
        "ENOTSOCK" => "socket operation on non-socket",
        "EDESTADDRREQ" => "destination address required",
        "EMSGSIZE" => "message too long",
        "EADDRINUSE" => "address already in use",
        "EADDRNOTAVAIL" => "address not available",
        "ENETDOWN" => "network is down",
        "ENETUNREACH" => "network is unreachable",
        "ECONNABORTED" => "software caused connection abort",
        "ECONNRESET" => "connection reset by peer",
        "ENOBUFS" => "no buffer space available",
        "EISCONN" => "socket is already connected",
        "ENOTCONN" => "socket is not connected",
        "ETIMEDOUT" => "connection timed out",
        "ECONNREFUSED" => "connection refused",
        "EHOSTDOWN" => "host is down",
        "EHOSTUNREACH" => "host is unreachable",
        "EALREADY" => "connection already in progress",
        "EDQUOT" => "disk quota exceeded",
        "ENOTSUP" => "operation not supported on socket",
        "EAFNOSUPPORT" => "address family not supported",
        "EAI_ADDRFAMILY" => "address family not supported",
        "EAI_AGAIN" => "temporary failure",
        "EAI_BADFLAGS" => "bad ai_flags value",
        "EAI_BADHINTS" => "invalid value for hints",
        "EAI_CANCELED" => "request canceled",
        "EAI_FAIL" => "permanent failure",
        "EAI_FAMILY" => "ai_family not supported",
        "EAI_MEMORY" => "out of memory",
        "EAI_NODATA" => "no address",
        "EAI_NONAME" => "unknown node or service",
        "EAI_OVERFLOW" => "argument buffer overflow",
        "EAI_PROTOCOL" => "resolved protocol is unknown",
        "EAI_SERVICE" => "service not available for socket type",
        "EAI_SOCKTYPE" => "socket type not supported",
        "ECANCELED" => "operation canceled",
        "ECHARSET" => "invalid Unicode character",
        "ENONET" => "machine is not on the network",
        "ENOPROTOOPT" => "protocol not available",
        "EOVERFLOW" => "value too large for defined data type",
        "EPROTONOSUPPORT" => "protocol not supported",
        "EPROTOTYPE" => "protocol wrong type for socket",
        "ERANGE" => "result too large",
        "ESHUTDOWN" => "cannot send after transport endpoint shutdown",
        "EOF" => "end of file",
        "EREMOTEIO" => "remote I/O error",
        "EFTYPE" => "inappropriate file type or format",
        "EILSEQ" => "illegal byte sequence",
        "ESOCKTNOSUPPORT" => "socket type not supported",
        "ENODATA" => "no data available",
        "EUNATCH" => "protocol driver not attached",
        "ENOEXEC" => "exec format error",
        _ => "unknown error",
    }
}

/// A Node system error: `ENOENT: no such file or directory, open '/x'` (`-> '/y'` with `dest`).
pub fn system_error(errno: i32, syscall: &str, path: Option<&str>, dest: Option<&str>) -> Error {
    let unnamed = format!("Unknown system error {}", -errno);
    let (code, text) = errno_code(errno).map_or((unnamed.as_str(), unnamed.as_str()), |code| (code, uv_message(code)));
    let mut message = format!("{code}: {text}, {syscall}");
    if let Some(p) = path {
        message.push_str(&format!(" '{p}'"));
    }
    if let Some(d) = dest {
        message.push_str(&format!(" -> '{d}'"));
    }
    let mut e = Error::new(message).with_prop("errno", -errno).with_code(code).with_prop("syscall", syscall);
    if let Some(p) = path {
        e = e.with_prop("path", p);
    }
    if let Some(d) = dest {
        e = e.with_prop("dest", d);
    }
    e
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        match e.raw_os_error().and_then(errno_code) {
            Some(code) => Error::new(format!("{code}: {}", uv_message(code))).with_prop("errno", -e.raw_os_error().unwrap_or(0)).with_code(code),
            None => Error::new(e.to_string()),
        }
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::named("SyntaxError", e.to_string())
    }
}
impl From<std::string::FromUtf8Error> for Error {
    fn from(e: std::string::FromUtf8Error) -> Self {
        Error::type_error(e.to_string())
    }
}
impl From<std::str::Utf8Error> for Error {
    fn from(e: std::str::Utf8Error) -> Self {
        Error::type_error(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Refused {
        status: u16,
    }
    impl ErrorClass for Refused {
        fn name(&self) -> Cow<'static, str> {
            "Refused".into()
        }
        fn message(&self) -> String {
            format!("refused {}", self.status)
        }
        fn code(&self) -> Option<String> {
            Some("REFUSED".into())
        }
    }

    #[test]
    fn a_class_survives_question_mark_and_clone() {
        fn f() -> Result<()> {
            Err(Refused { status: 409 })?;
            Ok(())
        }
        let e = f().unwrap_err().clone();
        assert_eq!(e.to_string(), "Refused: refused 409");
        assert_eq!(e.code(), Some("REFUSED"));
        assert_eq!(e.downcast_ref::<Refused>().map(|r| r.status), Some(409));
        assert!(!Error::new("x").is::<Refused>());
    }

    #[test]
    fn system_errors_read_as_nodes() {
        let e = system_error(libc::ENOENT, "open", Some("/x"), None);
        assert_eq!(e.message(), "ENOENT: no such file or directory, open '/x'");
        assert_eq!(e.code(), Some("ENOENT"));
    }
}
