//! `cdp/HTTPResponse.ts`.
use crate::errors::ProtocolError;
use crate::frame::Frame;
use crate::http_request::HTTPRequest;
use crate::value::{flag, text, text_or_empty};
use crate::Async;
use indexmap::IndexMap;
use rt::{Deferred, Error, Result};
use serde_json::{Value, json};
use std::cell::RefCell;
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
    body_loaded: Deferred<Result<()>>,
    content: RefCell<Option<Async<Vec<u8>>>>,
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
            body_loaded: Deferred::new(),
            content: RefCell::default(),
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
    /// `response.buffer()`: its body, once it is loaded.
    pub fn buffer(&self) -> Async<Vec<u8>> {
        if let Some(c) = &*self.0.content.borrow() {
            return c.clone();
        }
        let (loaded, request) = (self.0.body_loaded.promise(), self.request());
        let content = rt::spawn(async move {
            loaded.await?;
            let client = request.client().ok_or_else(|| Error::new("Target closed"))?;
            let answer = client.call("Network.getResponseBody", json!({ "requestId": request.id() })).await.map_err(|e| {
                match e.downcast_ref::<ProtocolError>() {
                    Some(p) if p.original_message == "No resource with given identifier found" => {
                        let message = "Could not load response body for this request. This might happen if the request is a preflight request.";
                        ProtocolError { message: message.into(), ..Default::default() }.into()
                    }
                    _ => e,
                }
            })?;
            let body = text_or_empty(&answer, "body");
            Ok(if flag(&answer, "base64Encoded") { rt::base64::decode(body) } else { body.as_bytes().to_vec() })
        });
        self.0.content.borrow_mut().get_or_insert(content).clone()
    }
    /// `response.text()`: rejects when the body is not UTF-8.
    pub fn text(&self) -> Async<String> {
        let content = self.buffer();
        rt::spawn(async move {
            let invalid = |_| Error::node("TypeError", "ERR_ENCODING_INVALID_ENCODED_DATA", "The encoded data was not valid for encoding utf-8");
            let text = String::from_utf8(content.await?).map_err(invalid)?;
            Ok(text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text))
        })
    }
    pub(crate) fn resolve_body(&self, result: Result<()>) {
        self.0.body_loaded.resolve(result);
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
