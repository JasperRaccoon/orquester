//! `Response` (`lib/web/fetch/response.js`).
use super::body::{Body, BodyInit, split};
use super::headers::{Headers, byte_string, byte_strings};
use crate::common::HeadersInit;
use crate::web_stream::ReadableStream;
use rt_core::{Error, Result};
use rt_js::url::Url;
use serde::Serialize;
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

pub(super) const NULL_BODY: [u16; 4] = [101, 204, 205, 304];
pub(super) const REDIRECT: [u16; 5] = [301, 302, 303, 307, 308];

/// The options of [`Response::new`].
#[derive(Clone, Debug)]
pub struct ResponseInit {
    /// 200 by default.
    pub status: u16,
    pub status_text: String,
    pub headers: HeadersInit,
}
impl Default for ResponseInit {
    fn default() -> Self {
        Self { status: 200, status_text: String::new(), headers: HeadersInit::default() }
    }
}
impl From<u16> for ResponseInit {
    fn from(status: u16) -> Self {
        Self { status, ..Self::default() }
    }
}
impl From<()> for ResponseInit {
    fn from((): ()) -> Self {
        Self::default()
    }
}

pub(super) struct Inner {
    /// `basic`, `cors`, `default` or `error`.
    pub kind: &'static str,
    pub status: u16,
    pub status_text: String,
    pub headers: Headers,
    pub urls: Vec<Url>,
    pub body: RefCell<Option<ReadableStream>>,
}
/// `Response`. Clones are the same response: its body is read once by any of them.
#[derive(Clone)]
pub struct Response(pub(super) Rc<Inner>);
impl Response {
    /// `new Response(body, init)`: `()` for no body; `init` may be just the status.
    pub fn new(body: impl Into<BodyInit>, init: impl Into<ResponseInit>) -> Result<Self> {
        Self::with_type(Body::extract(body.into())?, init.into())
    }
    /// `Response.json(value, init)`.
    pub fn from_json(value: &(impl Serialize + ?Sized), init: impl Into<ResponseInit>) -> Result<Self> {
        let body = Body::of(rt_js::json::stringify(value).into());
        Self::with_type(Some((body, Some("application/json"))), init.into())
    }
    /// `Response.redirect(url, status)`.
    pub fn redirect(url: &str, status: u16) -> Result<Self> {
        let to = Url::parse(url).map_err(|e| Error::type_error(format!("Failed to parse URL from {url}")).with_cause(e))?;
        if !REDIRECT.contains(&status) {
            return Err(Error::range_error(format!("Invalid status code {status}")));
        }
        let mut headers = Headers::default();
        headers.add("location", to.href());
        headers.immutable = true;
        Ok(Self::of(Inner { kind: "default", status, status_text: String::new(), headers, urls: vec![], body: RefCell::default() }))
    }
    /// `Response.error()`.
    pub fn error() -> Self {
        let mut headers = Headers::default();
        headers.immutable = true;
        Self::of(Inner { kind: "error", status: 0, status_text: String::new(), headers, urls: vec![], body: RefCell::default() })
    }
    pub(super) fn of(inner: Inner) -> Self {
        Self(Rc::new(inner))
    }
    fn with_type(body: Option<(Body, Option<&'static str>)>, init: ResponseInit) -> Result<Self> {
        byte_string(&init.status_text)?;
        byte_strings(&init.headers)?;
        if !(200..=599).contains(&init.status) {
            return Err(Error::range_error("init[\"status\"] must be in the range of 200 to 599, inclusive."));
        }
        if !init.status_text.chars().all(|c| matches!(c, '\t' | ' '..='~' | '\u{80}'..='\u{ff}')) {
            return Err(Error::type_error("Invalid statusText"));
        }
        let mut headers = Headers::new(init.headers)?;
        let body = match body {
            None => None,
            Some(_) if NULL_BODY.contains(&init.status) => {
                return Err(Error::type_error(format!("Response constructor: Invalid response status code {}", init.status)));
            }
            Some((body, kind)) => {
                if let Some(kind) = kind.filter(|_| !headers.has("content-type")) {
                    headers.add("content-type", kind);
                }
                Some(body.stream)
            }
        };
        let (status, status_text) = (init.status, init.status_text);
        Ok(Self::of(Inner { kind: "default", status, status_text, headers, urls: vec![], body: RefCell::new(body) }))
    }
    /// `status`.
    pub fn status(&self) -> u16 {
        self.0.status
    }
    /// `ok`: 200 to 299.
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.0.status)
    }
    /// `statusText`.
    pub fn status_text(&self) -> &str {
        &self.0.status_text
    }
    /// `headers`.
    pub fn headers(&self) -> &Headers {
        &self.0.headers
    }
    /// `headers.get(name)`.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.0.headers.get(name)
    }
    /// `url`: the last one asked, without its fragment; empty for a response of one's own.
    pub fn url(&self) -> String {
        self.0.urls.last().map(without_fragment).unwrap_or_default()
    }
    /// `redirected`.
    pub fn redirected(&self) -> bool {
        self.0.urls.len() > 1
    }
    /// `type`: `basic` for the origin asked, `cors` after a redirect to another, `default` for one's own.
    pub fn kind(&self) -> &'static str {
        self.0.kind
    }
    /// `clone()`: another response with the same body, each read once.
    pub fn duplicate(&self) -> Result<Self> {
        let body = split(&self.0.body, "Response.clone: Body has already been consumed.")?;
        let i = &self.0;
        Ok(Self::of(Inner {
            kind: i.kind,
            status: i.status,
            status_text: i.status_text.clone(),
            headers: i.headers.clone(),
            urls: i.urls.clone(),
            body: RefCell::new(body),
        }))
    }
}
impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Response").field("status", &self.0.status).field("headers", &self.0.headers).field("url", &self.url()).finish_non_exhaustive()
    }
}
/// `URLSerializer(url, true)`.
pub(super) fn without_fragment(url: &Url) -> String {
    let href = url.href();
    href.split_once('#').map_or(href, |(before, _)| before).to_string()
}
