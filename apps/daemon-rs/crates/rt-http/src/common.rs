//! What client and server share: status texts, methods, header values and their checks (`_http_common.js`).
use indexmap::IndexMap;
use rt_core::{Error, Result};
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use std::fmt;

/// `http.METHODS`.
pub const METHODS: [&str; 35] = [
    "ACL", "BIND", "CHECKOUT", "CONNECT", "COPY", "DELETE", "GET", "HEAD", "LINK", "LOCK", "M-SEARCH", "MERGE", "MKACTIVITY", "MKCALENDAR", "MKCOL",
    "MOVE", "NOTIFY", "OPTIONS", "PATCH", "POST", "PROPFIND", "PROPPATCH", "PURGE", "PUT", "QUERY", "REBIND", "REPORT", "SEARCH", "SOURCE",
    "SUBSCRIBE", "TRACE", "UNBIND", "UNLINK", "UNLOCK", "UNSUBSCRIBE",
];
/// `http.STATUS_CODES[status]`.
pub fn status_text(status: i64) -> Option<&'static str> {
    Some(match status {
        100 => "Continue",
        101 => "Switching Protocols",
        102 => "Processing",
        103 => "Early Hints",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        207 => "Multi-Status",
        208 => "Already Reported",
        226 => "IM Used",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        305 => "Use Proxy",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        417 => "Expectation Failed",
        418 => "I'm a Teapot",
        421 => "Misdirected Request",
        422 => "Unprocessable Entity",
        423 => "Locked",
        424 => "Failed Dependency",
        425 => "Too Early",
        426 => "Upgrade Required",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        451 => "Unavailable For Legal Reasons",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        506 => "Variant Also Negotiates",
        507 => "Insufficient Storage",
        508 => "Loop Detected",
        509 => "Bandwidth Limit Exceeded",
        510 => "Not Extended",
        511 => "Network Authentication Required",
        _ => return None,
    })
}

/// `_checkIsHttpToken(value)`.
pub fn is_http_token(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(crate::parser::is_token)
}
/// `_checkInvalidHeaderChar(value)`: true when it cannot go in a header.
pub fn has_invalid_header_char(value: &str) -> bool {
    !value.chars().all(|c| matches!(c, '\t' | ' '..='~' | '\u{80}'..='\u{ff}'))
}
/// `http.validateHeaderName(name, label)`.
pub fn validate_header_name(name: &str, label: &str) -> Result<()> {
    if is_http_token(name) {
        return Ok(());
    }
    Err(invalid_token(label, name))
}
/// `http.validateHeaderValue(name, value)`.
pub fn validate_header_value(name: &str, value: &HeaderValue) -> Result<()> {
    // A list is checked as `String(list)`; the comma changes nothing.
    if value.values().any(has_invalid_header_char) { Err(invalid_char("header content", Some(name))) } else { Ok(()) }
}

pub(crate) fn invalid_token(label: &str, value: &str) -> Error {
    Error::node("TypeError", "ERR_INVALID_HTTP_TOKEN", format!("{label} must be a valid HTTP token [\"{value}\"]"))
}
pub(crate) fn invalid_char(name: &str, field: Option<&str>) -> Error {
    let field = field.map_or(String::new(), |f| format!(" [\"{f}\"]"));
    Error::node("TypeError", "ERR_INVALID_CHAR", format!("Invalid character in {name}{field}"))
}
pub(crate) fn headers_sent(what: &str) -> Error {
    Error::node("Error", "ERR_HTTP_HEADERS_SENT", format!("Cannot {what} headers after they are sent to the client"))
}
pub(crate) fn invalid_status_code(status: i64) -> Error {
    Error::node("RangeError", "ERR_HTTP_INVALID_STATUS_CODE", format!("Invalid status code: {status}"))
}
pub(crate) fn stream_destroyed(call: &str) -> Error {
    Error::node("Error", "ERR_STREAM_DESTROYED", format!("Cannot call {call} after a stream was destroyed"))
}
/// `new ConnResetException(message)`: `aborted`, `socket hang up`.
pub(crate) fn conn_reset(message: &str) -> Error {
    Error::new(message).with_code("ECONNRESET")
}

/// Latin-1 text as bytes, as Node writes a header.
pub(crate) fn latin1(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u8).collect()
}

/// Latin-1 text that was UTF-8 all along: what `buffer.toString()` makes of the same bytes.
pub(crate) fn as_utf8(text: &str) -> String {
    String::from_utf8_lossy(&latin1(text)).into_owned()
}

/// A header's value: a string, or a list where it was given (or received, for `set-cookie`) several times.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeaderValue {
    One(String),
    Many(Vec<String>),
}
impl HeaderValue {
    /// The string; `None` for a list (`typeof value === "string"`).
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::One(v) => Some(v),
            Self::Many(_) => None,
        }
    }
    /// Every value.
    pub fn values(&self) -> impl Iterator<Item = &str> {
        match self {
            Self::One(v) => std::slice::from_ref(v),
            Self::Many(v) => v.as_slice(),
        }
        .iter()
        .map(String::as_str)
    }
    /// `Array.isArray(value) ? value[0] : value`.
    pub fn first(&self) -> Option<&str> {
        self.values().next()
    }
}
/// `String(value)`: a list is joined with commas.
impl fmt::Display for HeaderValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, v) in self.values().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            f.write_str(v)?;
        }
        Ok(())
    }
}
impl PartialEq<str> for HeaderValue {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == Some(other)
    }
}
impl PartialEq<&str> for HeaderValue {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == Some(*other)
    }
}
impl Serialize for HeaderValue {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::One(v) => s.serialize_str(v),
            Self::Many(v) => v.serialize(s),
        }
    }
}
macro_rules! value_from {
    ($($t:ty)*) => { $(impl From<$t> for HeaderValue { fn from(v: $t) -> Self { Self::One(v.to_string()) } })* };
}
value_from!(&str &String i32 i64 u16 u32 u64 usize);
impl From<String> for HeaderValue {
    fn from(v: String) -> Self {
        Self::One(v)
    }
}
impl From<std::borrow::Cow<'_, str>> for HeaderValue {
    fn from(v: std::borrow::Cow<'_, str>) -> Self {
        Self::One(v.into_owned())
    }
}
impl From<Vec<String>> for HeaderValue {
    fn from(v: Vec<String>) -> Self {
        Self::Many(v)
    }
}
impl From<&[&str]> for HeaderValue {
    fn from(v: &[&str]) -> Self {
        Self::Many(v.iter().map(ToString::to_string).collect())
    }
}

/// Headers as an object (`IncomingHttpHeaders`, `OutgoingHttpHeaders`): in the order they were set.
/// Names keep the case they were set with; `req.headers()` has them in lower case.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HttpHeaders(pub IndexMap<String, HeaderValue>);
impl HttpHeaders {
    pub fn new() -> Self {
        Self::default()
    }
    /// `headers[name]` when it is a string.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).and_then(HeaderValue::as_str)
    }
    /// `headers[name]`.
    pub fn value(&self, name: &str) -> Option<&HeaderValue> {
        self.0.get(name)
    }
    /// `headers[name] = value`.
    pub fn set(&mut self, name: impl Into<String>, value: impl Into<HeaderValue>) -> &mut Self {
        self.0.insert(name.into(), value.into());
        self
    }
    /// `delete headers[name]`.
    pub fn remove(&mut self, name: &str) -> Option<HeaderValue> {
        self.0.shift_remove(name)
    }
    /// `name in headers`.
    pub fn has(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
    /// `Object.entries(headers)`.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &HeaderValue)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
impl Serialize for HttpHeaders {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}
impl<K: Into<String>, V: Into<HeaderValue>> FromIterator<(K, V)> for HttpHeaders {
    fn from_iter<T: IntoIterator<Item = (K, V)>>(iter: T) -> Self {
        Self(iter.into_iter().map(|(k, v)| (k.into(), v.into())).collect())
    }
}
impl<K: Into<String>, V: Into<HeaderValue>, const N: usize> From<[(K, V); N]> for HttpHeaders {
    fn from(entries: [(K, V); N]) -> Self {
        entries.into_iter().collect()
    }
}
impl<K: Into<String>, V: Into<HeaderValue>> From<Vec<(K, V)>> for HttpHeaders {
    fn from(entries: Vec<(K, V)>) -> Self {
        entries.into_iter().collect()
    }
}
impl From<&HttpHeaders> for HttpHeaders {
    fn from(h: &HttpHeaders) -> Self {
        h.clone()
    }
}
impl From<()> for HttpHeaders {
    fn from((): ()) -> Self {
        Self::default()
    }
}

/// What `writeHead`, `writeInformation` and `request` take: an object, or Node's flat `[name, value, …]` list, which
/// keeps repeated names.
#[derive(Clone, Debug)]
pub enum HeadersInit {
    Object(HttpHeaders),
    List(Vec<(String, HeaderValue)>),
}
impl Default for HeadersInit {
    fn default() -> Self {
        Self::Object(HttpHeaders::default())
    }
}
impl HeadersInit {
    /// `[name, value, name, value, …]` (`rawHeaders`).
    pub fn raw<S: AsRef<str>>(list: &[S]) -> Self {
        Self::List(list.chunks_exact(2).map(|p| (p[0].as_ref().to_string(), p[1].as_ref().into())).collect())
    }
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Self::Object(o) => o.is_empty(),
            Self::List(l) => l.is_empty(),
        }
    }
    pub(crate) fn entries(self) -> Vec<(String, HeaderValue)> {
        match self {
            Self::Object(o) => o.0.into_iter().collect(),
            Self::List(l) => l,
        }
    }
}
impl<T: Into<HttpHeaders>> From<T> for HeadersInit {
    fn from(h: T) -> Self {
        Self::Object(h.into())
    }
}
