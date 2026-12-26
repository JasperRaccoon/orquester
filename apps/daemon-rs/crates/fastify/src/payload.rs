//! What a handler answers with.
use crate::Reply;
use bytes::Bytes;
use rt::stream::{AnyStream, Readable};
use rt::{Error, json};
use serde::Serialize;
use serde_json::Value;

/// A value `reply.send` takes, and what a handler, an error handler or an `onSend` hook returns.
#[derive(Clone, Debug, Default)]
pub enum Payload {
    /// `undefined`: an empty body.
    #[default]
    Undefined,
    /// `null`: the JSON text `null`; an empty body from an `onSend` hook or with a content type that is not JSON.
    Null,
    /// An object, list, number or boolean: serialised as JSON.
    Json(Value),
    /// The same, already serialised ([`Payload::json`]).
    Serialized(String),
    /// A string: `text/plain` unless the reply has a content type.
    Text(String),
    /// Bytes: `application/octet-stream` unless the reply has a content type.
    Buffer(Bytes),
    /// Piped to the client; no content type of its own.
    Stream(Readable),
    /// Answered as an error, through the error handlers.
    Error(Error),
    /// `return reply`: the answer was given, or will be, on the reply itself.
    Reply,
    /// What a handler that is not `async` returns when it answers later, from a callback.
    Pending,
}
impl Payload {
    /// `value` as JSON: any `Serialize`. `null` and a plain string are what they would be in JavaScript.
    pub fn json<T: Serialize + ?Sized>(value: &T) -> Self {
        let text = json::stringify(value);
        match text.as_bytes() {
            b"null" => Self::Null,
            [b'"', ..] => json::parse(&text).ok().and_then(|v| v.as_str().map(|s| Self::Text(s.into()))).unwrap_or(Self::Serialized(text)),
            _ => Self::Serialized(text),
        }
    }
    /// The JSON value of an object payload.
    pub fn to_value(&self) -> Option<Value> {
        match self {
            Self::Null => Some(Value::Null),
            Self::Json(v) => Some(v.clone()),
            Self::Serialized(t) => json::parse(t).ok(),
            Self::Text(t) => Some(t.as_str().into()),
            _ => None,
        }
    }
    /// `typeof payload`.
    pub(crate) fn type_of(&self) -> &'static str {
        match self {
            Self::Json(v) => json::type_of(v),
            Self::Serialized(t) if t.starts_with(['t', 'f']) => "boolean",
            Self::Serialized(t) if !t.starts_with(['{', '[']) => "number",
            _ => "object",
        }
    }
    /// The bytes of a string or buffer payload: what an `onSend` hook sees of anything but a stream.
    pub fn bytes(&self) -> Option<Bytes> {
        match self {
            Self::Text(t) | Self::Serialized(t) => Some(t.clone().into()),
            Self::Buffer(b) => Some(b.clone()),
            _ => None,
        }
    }
    /// The text of a string payload.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(t) | Self::Serialized(t) => Some(t),
            _ => None,
        }
    }
}
impl From<()> for Payload {
    fn from((): ()) -> Self {
        Self::Undefined
    }
}
impl From<Value> for Payload {
    fn from(v: Value) -> Self {
        match v {
            Value::Null => Self::Null,
            Value::String(s) => Self::Text(s),
            v => Self::Json(v),
        }
    }
}
impl From<&str> for Payload {
    fn from(s: &str) -> Self {
        Self::Text(s.into())
    }
}
impl From<String> for Payload {
    fn from(s: String) -> Self {
        Self::Text(s)
    }
}
impl From<Bytes> for Payload {
    fn from(b: Bytes) -> Self {
        Self::Buffer(b)
    }
}
impl From<Vec<u8>> for Payload {
    fn from(b: Vec<u8>) -> Self {
        Self::Buffer(b.into())
    }
}
impl From<Readable> for Payload {
    fn from(s: Readable) -> Self {
        Self::Stream(s)
    }
}
impl From<rt::fs::ReadStream> for Payload {
    fn from(s: rt::fs::ReadStream) -> Self {
        s.stream().as_readable().map_or(Self::Undefined, Self::Stream)
    }
}
impl From<rt::http::IncomingMessage> for Payload {
    fn from(s: rt::http::IncomingMessage) -> Self {
        Self::Stream(s.into())
    }
}
impl From<Error> for Payload {
    fn from(e: Error) -> Self {
        Self::Error(e)
    }
}
impl From<Reply> for Payload {
    fn from(_: Reply) -> Self {
        Self::Reply
    }
}
impl From<&Reply> for Payload {
    fn from(_: &Reply) -> Self {
        Self::Reply
    }
}
impl From<bool> for Payload {
    fn from(b: bool) -> Self {
        Self::Json(b.into())
    }
}
impl From<i64> for Payload {
    fn from(n: i64) -> Self {
        Self::Json(n.into())
    }
}
/// `undefined` for `None`.
impl<T: Into<Payload>> From<Option<T>> for Payload {
    fn from(v: Option<T>) -> Self {
        v.map_or(Self::Undefined, Into::into)
    }
}
