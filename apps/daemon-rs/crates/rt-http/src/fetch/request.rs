//! `Request` and the options of `fetch` (`lib/web/fetch/request.js`).
use super::body::{Body, BodyInit, split};
use super::headers::{Headers, byte_string, byte_strings};
use crate::common::{HeadersInit, is_http_token};
use crate::undici::Dispatcher;
use crate::web_stream::ReadableStream;
use bytes::Bytes;
use rt_core::abort::AbortSignal;
use rt_core::{Error, Result};
use rt_js::url::Url;
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

/// `redirect`: what is done about a redirect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Redirect {
    /// Up to 20 of them.
    #[default]
    Follow,
    /// `fetch` fails.
    Error,
    /// It is the response.
    Manual,
}

/// The options of `fetch(url, init)`.
#[derive(Clone, Default)]
pub struct RequestInit {
    /// GET by default.
    pub method: Option<String>,
    pub headers: HeadersInit,
    pub body: BodyInit,
    pub signal: Option<AbortSignal>,
    pub redirect: Option<Redirect>,
    /// undici's: whose connections it goes over.
    pub dispatcher: Option<Dispatcher>,
}
impl fmt::Debug for RequestInit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = &mut f.debug_struct("RequestInit");
        s.field("method", &self.method).field("headers", &self.headers).field("body", &self.body).field("redirect", &self.redirect).finish_non_exhaustive()
    }
}
impl From<()> for RequestInit {
    fn from((): ()) -> Self {
        Self::default()
    }
}

pub(super) struct Inner {
    pub method: String,
    pub url: Url,
    pub headers: Headers,
    pub body: RefCell<Option<ReadableStream>>,
    /// What the body was made of, when it is not a stream.
    pub source: Option<Bytes>,
    pub signal: AbortSignal,
    pub redirect: Redirect,
    pub dispatcher: Option<Dispatcher>,
}
/// `Request`. Clones are the same request.
#[derive(Clone)]
pub struct Request(pub(super) Rc<Inner>);
impl Request {
    /// `new Request(url, init)`.
    pub fn new(url: impl ToString, init: impl Into<RequestInit>) -> Result<Self> {
        let (text, init) = (url.to_string(), init.into());
        byte_strings(&init.headers)?;
        let url = Url::parse(&text).map_err(|e| Error::type_error(format!("Failed to parse URL from {text}")).with_cause(e))?;
        if !url.username().is_empty() || !url.password().is_empty() {
            return Err(Error::type_error(format!("Request cannot be constructed from a URL that includes credentials: {text}")));
        }
        let method = init.method.map_or_else(|| Ok("GET".into()), |m| normalize_method(&m))?;
        let mut headers = Headers::new(init.headers)?;
        if !init.body.is_none() && (method == "GET" || method == "HEAD") {
            return Err(Error::type_error("Request with GET/HEAD method cannot have body."));
        }
        let (body, source) = match Body::extract(init.body)? {
            None => (None, None),
            Some((body, kind)) => {
                if let Some(kind) = kind.filter(|_| !headers.has("content-type")) {
                    headers.add("content-type", kind);
                }
                (Some(body.stream), body.source)
            }
        };
        Ok(Self(Rc::new(Inner {
            method,
            url,
            headers,
            body: RefCell::new(body),
            source,
            signal: init.signal.unwrap_or_else(AbortSignal::never),
            redirect: init.redirect.unwrap_or_default(),
            dispatcher: init.dispatcher,
        })))
    }
    /// `method`.
    pub fn method(&self) -> &str {
        &self.0.method
    }
    /// `url`.
    pub fn url(&self) -> &str {
        self.0.url.href()
    }
    /// `headers`.
    pub fn headers(&self) -> &Headers {
        &self.0.headers
    }
    /// `signal`: the one it was given, or one that never aborts.
    pub fn signal(&self) -> &AbortSignal {
        &self.0.signal
    }
    /// `redirect`.
    pub fn redirect(&self) -> Redirect {
        self.0.redirect
    }
    /// `clone()`: another request with the same body, each sent or read once.
    pub fn duplicate(&self) -> Result<Self> {
        let body = split(&self.0.body, "unusable")?;
        let i = &self.0;
        Ok(Self(Rc::new(Inner {
            method: i.method.clone(),
            url: i.url.clone(),
            headers: i.headers.clone(),
            body: RefCell::new(body),
            source: i.source.clone(),
            signal: i.signal.clone(),
            redirect: i.redirect,
            dispatcher: i.dispatcher.clone(),
        })))
    }
}

fn normalize_method(method: &str) -> Result<String> {
    byte_string(method)?;
    if !is_http_token(method) {
        return Err(Error::type_error(format!("'{method}' is not a valid HTTP method.")));
    }
    let upper = method.to_uppercase();
    Ok(match upper.as_str() {
        "CONNECT" | "TRACE" | "TRACK" => return Err(Error::type_error(format!("'{method}' HTTP method is unsupported."))),
        "DELETE" | "GET" | "HEAD" | "OPTIONS" | "POST" | "PUT" => upper,
        // `patch` stays as it is, and most servers will not have it.
        _ => method.into(),
    })
}
