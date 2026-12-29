//! `cdp/HTTPResponse.ts`.
use crate::frame::Frame;
use crate::http_request::HTTPRequest;
use crate::value::{flag, text, text_or_empty};
use indexmap::IndexMap;
use serde_json::Value;
use std::rc::Rc;

/// `HTTPResponse`. Clones are the same response.
#[derive(Clone)]
pub struct HTTPResponse(Rc<Inner>);
struct Inner {
    request: HTTPRequest,
    status: i64,
    status_text: String,
    headers: IndexMap<String, String>,
    from_disk_cache: bool,
    from_service_worker: bool,
}
impl HTTPResponse {
    /// From the event's `response`, and the `responseReceivedExtraInfo` that goes with it.
    pub(crate) fn new(request: &HTTPRequest, payload: &Value, extra_info: Option<&Value>) -> Self {
        let status_text = extra_info.and_then(status_text_of).unwrap_or_else(|| text_or_empty(payload, "statusText").to_owned());
        let from = extra_info.unwrap_or(payload);
        let status = from.get(if extra_info.is_some() { "statusCode" } else { "status" });
        let headers = from.get("headers").and_then(Value::as_object).into_iter().flatten();
        Self(Rc::new(Inner {
            request: request.clone(),
            status: status.and_then(Value::as_i64).unwrap_or_default(),
            status_text,
            headers: headers.map(|(k, v)| (k.to_lowercase(), rt::json::string(v))).collect(),
            from_disk_cache: flag(payload, "fromDiskCache"),
            from_service_worker: flag(payload, "fromServiceWorker"),
        }))
    }
    /// `response.url()`.
    pub fn url(&self) -> &str {
        self.0.request.url()
    }
    /// `response.status()`.
    pub fn status(&self) -> i64 {
        self.0.status
    }
    /// `response.ok()`.
    pub fn ok(&self) -> bool {
        self.0.status == 0 || (200..=299).contains(&self.0.status)
    }
    /// `response.statusText()`.
    pub fn status_text(&self) -> &str {
        &self.0.status_text
    }
    /// `response.headers()`: names in lower case.
    pub fn headers(&self) -> &IndexMap<String, String> {
        &self.0.headers
    }
    /// `response.request()`.
    pub fn request(&self) -> HTTPRequest {
        self.0.request.clone()
    }
    /// `response.frame()`.
    pub fn frame(&self) -> Option<Rc<Frame>> {
        self.0.request.frame()
    }
    /// `response.fromCache()`.
    pub fn from_cache(&self) -> bool {
        self.0.from_disk_cache || self.0.request.from_memory_cache()
    }
    /// `response.fromServiceWorker()`.
    pub fn from_service_worker(&self) -> bool {
        self.0.from_service_worker
    }
}
/// The reason phrase, which HTTP/1's raw headers alone have.
fn status_text_of(extra_info: &Value) -> Option<String> {
    let first_line = text(extra_info, "headersText")?.split('\r').next()?;
    if first_line.is_empty() || rt::str16::len(first_line) > 1000 {
        return None;
    }
    let m = rt::re!("[^ ]* [^ ]* (.*)").exec(first_line)?;
    m.get(1).filter(|t| !t.is_empty()).map(str::to_owned)
}
