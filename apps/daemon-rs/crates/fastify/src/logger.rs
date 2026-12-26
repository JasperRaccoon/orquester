//! `app.log`: pino 9's newline-delimited JSON, with fastify's serializers.
use crate::{Reply, Request};
use indexmap::IndexMap;
use rt::error::Own;
use rt::{Error, json};
use serde_json::{Map, Value};
use std::rc::Rc;

/// pino's levels, by their number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Trace = 10,
    Debug = 20,
    Info = 30,
    Warn = 40,
    Error = 50,
    Fatal = 60,
    Silent = 70,
}
/// `serializers.req`: what a log line says about the request.
pub type ReqSerializer = Rc<dyn Fn(&Request) -> Value>;
/// `serializers.res`: what a log line says about the reply.
pub type ResSerializer = Rc<dyn Fn(&Reply) -> Value>;
/// Where lines go, each with its `\n`: `stream.write(line)`.
pub type LogStream = Rc<dyn Fn(&str)>;

/// `Fastify({ logger: { level, stream, serializers } })`.
#[derive(Clone)]
pub struct LoggerOptions {
    /// `info` by default.
    pub level: Level,
    /// stdout by default.
    pub stream: Option<LogStream>,
    /// `{ method, url, hostname, remoteAddress, remotePort }` by default.
    pub req: Option<ReqSerializer>,
    /// `{ statusCode }` by default.
    pub res: Option<ResSerializer>,
}
impl Default for LoggerOptions {
    fn default() -> Self {
        Self { level: Level::Info, stream: None, req: None, res: None }
    }
}

/// One value of a line's object.
#[derive(Clone)]
pub enum LogValue {
    Json(Value),
    /// Written as pino's `err` serializer does.
    Error(Error),
    Request(Request),
    Reply(Reply),
}
impl From<Value> for LogValue {
    fn from(v: Value) -> Self {
        Self::Json(v)
    }
}
impl From<&Error> for LogValue {
    fn from(e: &Error) -> Self {
        Self::Error(e.clone())
    }
}
macro_rules! log_value {
    ($($t:ty)*) => { $(impl From<$t> for LogValue { fn from(v: $t) -> Self { Self::Json(Value::from(v)) } })* };
}
log_value!(&str String bool i64 f64);

/// The object of `log.info(object, message)`: [`Fields::err`], [`Fields::set`], or `json!({ … })` as it is.
#[derive(Clone, Default)]
pub struct Fields(IndexMap<String, LogValue>);
impl Fields {
    pub fn new() -> Self {
        Self::default()
    }
    /// `{ err: error }`.
    pub fn err(error: &Error) -> Self {
        Self::new().set("err", error)
    }
    /// `{ …, [key]: value }`.
    pub fn set(mut self, key: &str, value: impl Into<LogValue>) -> Self {
        self.0.insert(key.into(), value.into());
        self
    }
}
impl From<Value> for Fields {
    fn from(v: Value) -> Self {
        match v {
            Value::Object(o) => Self(o.into_iter().map(|(k, v)| (k, LogValue::Json(v))).collect()),
            _ => Self::new(),
        }
    }
}
/// `log.error(error)`: `{ err: error }`.
impl From<&Error> for Fields {
    fn from(e: &Error) -> Self {
        Self::err(e)
    }
}

struct Inner {
    level: Level,
    stream: LogStream,
    /// `,"pid":…,"hostname":…` and the children's own.
    bindings: String,
    req: ReqSerializer,
    res: ResSerializer,
}
/// `FastifyBaseLogger`; clones are the same logger. Without a `logger` option it writes nothing.
#[derive(Clone, Default)]
pub struct Logger(Option<Rc<Inner>>);
impl std::fmt::Debug for Logger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Logger")
    }
}

macro_rules! levels {
    ($($(#[$doc:meta])* $name:ident $with:ident $level:ident;)*) => {$(
        $(#[$doc])*
        pub fn $name(&self, message: &str) {
            self.write(Level::$level, None, Some(message));
        }
        /// The same, with an object: `(object, message)`. Without a message it is the error's own.
        pub fn $with<'a>(&self, fields: impl Into<Fields>, message: impl Into<Option<&'a str>>) {
            self.write(Level::$level, Some(fields.into()), message.into());
        }
    )*};
}
impl Logger {
    /// A logger that writes nothing (`logger: false`).
    pub fn none() -> Self {
        Self(None)
    }
    /// `pino(options, stream)`.
    pub fn new(options: LoggerOptions) -> Self {
        let bindings = format!(",\"pid\":{},\"hostname\":{}", rt::process::pid(), json::quote(&rt::os::hostname()));
        let stream = options.stream.unwrap_or_else(|| {
            Rc::new(|line| {
                use std::io::Write;
                // A log nobody reads must not end the process.
                let _ = std::io::stdout().write_all(line.as_bytes());
            })
        });
        let req = options.req.unwrap_or_else(|| Rc::new(default_req));
        let res = options.res.unwrap_or_else(|| Rc::new(|reply| serde_json::json!({ "statusCode": reply.status_code() })));
        Self(Some(Rc::new(Inner { level: options.level, stream, bindings, req, res })))
    }
    /// `logger.child(bindings)`: every line of it says them.
    pub fn child(&self, bindings: impl Into<Fields>) -> Self {
        self.child_at(bindings, None)
    }
    pub(crate) fn child_at(&self, bindings: impl Into<Fields>, level: Option<Level>) -> Self {
        let Some(i) = &self.0 else { return Self(None) };
        let mut all = i.bindings.clone();
        i.fields(&mut all, bindings.into());
        Self(Some(Rc::new(Inner {
            level: level.unwrap_or(i.level),
            stream: i.stream.clone(),
            bindings: all,
            req: i.req.clone(),
            res: i.res.clone(),
        })))
    }
    /// `logger.isLevelEnabled(level)`.
    pub fn is_level_enabled(&self, level: Level) -> bool {
        self.0.as_ref().is_some_and(|i| level >= i.level)
    }
    /// Whether there is a logger at all.
    pub(crate) fn exists(&self) -> bool {
        self.0.is_some()
    }
    levels! {
        /// `log.trace(message)`.
        trace trace_with Trace;
        /// `log.debug(message)`.
        debug debug_with Debug;
        /// `log.info(message)`.
        info info_with Info;
        /// `log.warn(message)`.
        warn warn_with Warn;
        /// `log.error(message)`; `log.error(error)` is `error_with(&error, None)`.
        error error_with Error;
        /// `log.fatal(message)`.
        fatal fatal_with Fatal;
    }
    fn write(&self, level: Level, fields: Option<Fields>, message: Option<&str>) {
        let Some(i) = self.0.as_ref().filter(|i| level >= i.level) else { return };
        let mut line = format!("{{\"level\":{},\"time\":{}{}", level as i64, rt::time::now_ms(), i.bindings);
        let mut own = None;
        if let Some(f) = fields {
            if let (None, false, Some(LogValue::Error(e))) = (message, f.0.contains_key("msg"), f.0.get("err")) {
                own = Some(e.message().to_string());
            }
            i.fields(&mut line, f);
        }
        if let Some(m) = message.or(own.as_deref()) {
            line.push_str(",\"msg\":");
            line.push_str(&json::quote(m));
        }
        line.push_str("}\n");
        (i.stream)(&line);
    }
}
impl Inner {
    fn fields(&self, line: &mut String, fields: Fields) {
        for (key, value) in fields.0 {
            let value = match value {
                LogValue::Json(v) => v,
                LogValue::Error(e) => error_value(&e),
                LogValue::Request(r) => (self.req)(&r),
                LogValue::Reply(r) => (self.res)(&r),
            };
            line.push(',');
            line.push_str(&json::quote(&key));
            line.push(':');
            line.push_str(&json::stringify(&value));
        }
    }
}
fn default_req(r: &Request) -> Value {
    let mut out = Map::new();
    out.insert("method".into(), r.method().into());
    out.insert("url".into(), r.url().into());
    let raw = r.raw();
    let more = [
        ("version", raw.header("accept-version").map(Value::from)),
        ("hostname", r.hostname().map(Value::from)),
        ("remoteAddress", r.ip().map(Value::from)),
        ("remotePort", raw.socket().and_then(|s| s.remote_port()).map(Value::from)),
    ];
    out.extend(more.into_iter().filter_map(|(k, v)| Some((k.to_string(), v?))));
    Value::Object(out)
}

/// What `for (key in error)` finds on the prototype of a `DOMException`, each with its place from 1 on as its value.
const DOM_EXCEPTION_CODES: [&str; 25] = [
    "INDEX_SIZE_ERR", "DOMSTRING_SIZE_ERR", "HIERARCHY_REQUEST_ERR", "WRONG_DOCUMENT_ERR", "INVALID_CHARACTER_ERR", "NO_DATA_ALLOWED_ERR",
    "NO_MODIFICATION_ALLOWED_ERR", "NOT_FOUND_ERR", "NOT_SUPPORTED_ERR", "INUSE_ATTRIBUTE_ERR", "INVALID_STATE_ERR", "SYNTAX_ERR",
    "INVALID_MODIFICATION_ERR", "NAMESPACE_ERR", "INVALID_ACCESS_ERR", "VALIDATION_ERR", "TYPE_MISMATCH_ERR", "SECURITY_ERR", "NETWORK_ERR",
    "ABORT_ERR", "URL_MISMATCH_ERR", "QUOTA_EXCEEDED_ERR", "TIMEOUT_ERR", "INVALID_NODE_TYPE_ERR", "DATA_CLONE_ERR",
];
/// `pino.stdSerializers.err(error)`: `type`, `message` and `stack` with their causes, then what else can be read of it.
/// There are no JavaScript frames, so `stack` is its first line.
pub fn error_value(error: &Error) -> Value {
    let chain: Vec<&Error> = std::iter::successors(Some(error), |e| e.cause()).collect();
    let join = |of: &dyn Fn(&Error) -> String, by: &str| chain.iter().map(|e| of(e)).collect::<Vec<_>>().join(by);
    let mut out = Map::new();
    let mut set = |key: &str, value: Value| {
        if !out.contains_key(key) {
            out.insert(key.into(), value);
        }
    };
    set("type", error.class_name().into());
    set("message", join(&|e| e.message().into(), ": ").into());
    set("stack", join(&Error::head, "\ncaused by: ").into());
    if let Some(errors) = error.errors() {
        set("aggregateErrors", errors.iter().map(error_value).collect());
    }
    for (key, value) in error.own() {
        match value {
            Own::Value(value) => set(key, value.into_owned()),
            Own::Error(inner) if key != "cause" => set(key, error_value(inner)),
            Own::Errors(errors) => set(key, errors.iter().map(error_value).collect()),
            Own::Error(_) | Own::Undefined | Own::Function => {}
        }
    }
    if error.class_name() == "DOMException" {
        set("name", error.name().into());
        let code = if error.name() == "TimeoutError" { "TIMEOUT_ERR" } else { "ABORT_ERR" };
        set("code", DOM_EXCEPTION_CODES.iter().position(|known| *known == code).map(|at| at + 1).into());
        for (at, key) in DOM_EXCEPTION_CODES.iter().enumerate() {
            set(key, (at + 1).into());
        }
    }
    for (key, value) in error.prototype().into_iter().flatten() {
        set(key, value.clone());
    }
    Value::Object(out)
}
