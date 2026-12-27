//! What `fetch` sends and answers with (`lib/web/fetch/body.js`).
use crate::web_stream::{Controller, ReadableStream, UnderlyingSource};
use bytes::Bytes;
use rt_core::{Error, Result, next_tick};
use rt_js::url::UrlSearchParams;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::cell::RefCell;

/// `BodyInit | null`: what a request or a response is given as its body.
#[derive(Clone, Debug, Default)]
pub enum BodyInit {
    /// `null` or not given.
    #[default]
    None,
    /// Sent as UTF-8, `text/plain;charset=UTF-8` unless the headers say otherwise.
    Text(String),
    Bytes(Bytes),
    /// `application/x-www-form-urlencoded;charset=UTF-8`.
    Params(UrlSearchParams),
    /// Sent chunked, as it comes.
    Stream(ReadableStream),
}
impl BodyInit {
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
    /// `String(body)`: what a fake `fetch` looks at. Nothing for a stream.
    pub fn text(&self) -> String {
        match self {
            Self::None | Self::Stream(_) => String::new(),
            Self::Text(t) => t.clone(),
            Self::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
            Self::Params(p) => p.to_string(),
        }
    }
    /// `JSON.parse(String(body))`.
    pub fn json(&self) -> Result<Value> {
        rt_js::json::parse(&self.text())
    }
}
macro_rules! from {
    ($($t:ty, $v:ident => $e:expr;)*) => { $(impl From<$t> for BodyInit { fn from($v: $t) -> Self { $e } })* };
}
from! {
    (), _v => Self::None;
    &str, v => Self::Text(v.into());
    &String, v => Self::Text(v.clone());
    String, v => Self::Text(v);
    Bytes, v => Self::Bytes(v);
    Vec<u8>, v => Self::Bytes(v.into());
    &[u8], v => Self::Bytes(Bytes::copy_from_slice(v));
    UrlSearchParams, v => Self::Params(v);
    ReadableStream, v => Self::Stream(v);
}
impl<T: Into<BodyInit>> From<Option<T>> for BodyInit {
    fn from(v: Option<T>) -> Self {
        v.map_or(Self::None, Into::into)
    }
}

/// A body with where it came from, if it can be sent again.
#[derive(Clone)]
pub(super) struct Body {
    pub stream: ReadableStream,
    pub source: Option<Bytes>,
}
impl Body {
    pub fn of(source: Bytes) -> Self {
        let all = source.clone();
        // Nothing before it is asked for, and then the end as well.
        let pull = move |c: &Controller| {
            if !all.is_empty() {
                c.enqueue(all.clone())?;
            }
            let c = c.clone();
            next_tick(move || {
                // It may have been cancelled by then.
                let _ = c.close();
            });
            Ok(())
        };
        Self { stream: ReadableStream::new(UnderlyingSource::new().bytes().pull(pull)), source: Some(source) }
    }
    /// `extractBody(object)`: with the content type it brings along.
    pub fn extract(init: BodyInit) -> Result<Option<(Self, Option<&'static str>)>> {
        Ok(Some(match init {
            BodyInit::None => return Ok(None),
            BodyInit::Text(t) => (Self::of(t.into()), Some("text/plain;charset=UTF-8")),
            BodyInit::Bytes(b) => (Self::of(b), None),
            BodyInit::Params(p) => (Self::of(p.to_string().into()), Some("application/x-www-form-urlencoded;charset=UTF-8")),
            BodyInit::Stream(s) if s.disturbed() || s.locked() => {
                return Err(Error::type_error("Response body object should not be disturbed or locked"));
            }
            BodyInit::Stream(stream) => (Self { stream, source: None }, None),
        }))
    }
}

/// `cloneBody`: its body becomes one half of itself, the other is returned.
pub(super) fn split(body: &RefCell<Option<ReadableStream>>, unusable: &str) -> Result<Option<ReadableStream>> {
    let Some(b) = body.borrow().clone() else { return Ok(None) };
    if b.locked() || b.disturbed() {
        return Err(Error::type_error(unusable));
    }
    let (one, other) = b.tee()?;
    body.replace(Some(one));
    Ok(Some(other))
}
/// `consumeBody`.
pub(super) async fn consume(body: Option<ReadableStream>) -> Result<Vec<u8>> {
    let Some(stream) = body else { return Ok(vec![]) };
    if stream.locked() || stream.disturbed() {
        return Err(Error::type_error("Body is unusable: Body has already been read"));
    }
    stream.read_all().await
}
/// `utf8DecodeBytes`.
pub(super) fn decode(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).into_owned()
}
macro_rules! mixin {
    ($t:ident) => {
        /// Reading the body, once.
        impl $t {
            /// `text()`.
            pub async fn text(&self) -> Result<String> {
                Ok(decode(&consume(self.body()).await?))
            }
            /// `json()`: V8's error for what is not.
            pub async fn json(&self) -> Result<Value> {
                rt_js::json::parse(&self.text().await?)
            }
            /// `json()` as a `T`.
            pub async fn json_as<T: DeserializeOwned>(&self) -> Result<T> {
                rt_js::json::parse_as(&self.text().await?)
            }
            /// `arrayBuffer()`, `bytes()`.
            pub async fn bytes(&self) -> Result<Vec<u8>> {
                consume(self.body()).await
            }
            /// `body`: `None` for null.
            pub fn body(&self) -> Option<ReadableStream> {
                self.0.body.borrow().clone()
            }
            /// `bodyUsed`.
            pub fn body_used(&self) -> bool {
                self.0.body.borrow().as_ref().is_some_and(ReadableStream::disturbed)
            }
        }
    };
}
pub(super) use mixin;
use super::request::Request;
use super::response::Response;
mixin!(Request);
mixin!(Response);
