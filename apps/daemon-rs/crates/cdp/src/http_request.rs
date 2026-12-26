//! `api/HTTPRequest.ts` and `cdp/HTTPRequest.ts`: a request of a page, and what `setRequestInterception(true)` lets you do to it.
use crate::connection::CdpCDPSession;
use crate::errors::{ProtocolError, ensure};
use crate::frame::Frame;
use crate::http_response::HTTPResponse;
use crate::value::{defined, flag, text, text_or_empty};
use crate::{Async, fail};
use indexmap::IndexMap;
use rt::{Error, LocalBoxFuture, Promise, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `ContinueRequestOverrides`: what to change of a request; `None` leaves it.
#[derive(Clone, Debug, Default)]
pub struct ContinueRequestOverrides {
    /// Not seen by the page: no redirect.
    pub url: Option<String>,
    pub method: Option<String>,
    pub post_data: Option<String>,
    /// All of them, not just those that change.
    pub headers: Option<Vec<(String, String)>>,
}
/// `ResponseForRequest`.
#[derive(Clone, Debug, Default)]
pub struct ResponseForRequest {
    /// 0 is 200.
    pub status: i64,
    /// Lowercased when sent; a name twice is sent twice.
    pub headers: Vec<(String, String)>,
    pub content_type: Option<String>,
    /// Sets `content-length`, unless `headers` has it.
    pub body: Vec<u8>,
}

/// What a `request` listener started, awaited before the next one runs and the request goes on.
type InterceptAction = Box<dyn FnOnce() -> LocalBoxFuture<'static, ()>>;

/// `HTTPRequest`. Clones are the same request.
#[derive(Clone)]
pub struct HTTPRequest(Rc<Inner>);
struct Inner {
    id: String,
    interception_id: Option<String>,
    interception_enabled: bool,
    handled: Cell<bool>,
    actions: RefCell<Vec<InterceptAction>>,
    client: RefCell<Option<Rc<CdpCDPSession>>>,
    frame: Option<Rc<Frame>>,
    is_navigation_request: bool,
    url: String,
    resource_type: String,
    method: String,
    post_data: Option<String>,
    has_post_data: bool,
    headers: RefCell<IndexMap<String, String>>,
    redirect_chain: Rc<RefCell<Vec<HTTPRequest>>>,
    response: RefCell<Option<HTTPResponse>>,
    failure_text: RefCell<Option<String>>,
    from_memory_cache: Cell<bool>,
}
impl HTTPRequest {
    /// From a `Network.requestWillBeSent` or `Fetch.requestPaused` event.
    pub(crate) fn new(
        client: Option<Rc<CdpCDPSession>>,
        frame: Option<Rc<Frame>>,
        interception_id: Option<String>,
        interception_enabled: bool,
        event: &Value,
        redirect_chain: Rc<RefCell<Vec<HTTPRequest>>>,
    ) -> Self {
        let request = event.get("request").unwrap_or(&Value::Null);
        let kind = text(event, "type");
        let id = text_or_empty(event, "requestId").to_owned();
        let entries = request.get("postDataEntries").and_then(Value::as_array).filter(|e| !e.is_empty());
        let post_data = match entries {
            Some(entries) => {
                let bytes: Vec<u8> = entries.iter().filter_map(|e| text(e, "bytes")).flat_map(rt::base64::decode).collect();
                let text = String::from_utf8_lossy(&bytes);
                // `TextDecoder` leaves a byte order mark out.
                Some(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
            }
            None => request.get("postData").and_then(Value::as_str).map(str::to_owned),
        };
        let this = Self(Rc::new(Inner {
            is_navigation_request: event.get("loaderId").and_then(Value::as_str) == Some(&id) && kind == Some("Document"),
            id,
            interception_id,
            interception_enabled,
            handled: Cell::new(false),
            actions: RefCell::default(),
            client: RefCell::new(client),
            frame,
            url: format!("{}{}", text_or_empty(request, "url"), text_or_empty(request, "urlFragment")),
            resource_type: kind.unwrap_or("other").to_lowercase(),
            method: text_or_empty(request, "method").to_owned(),
            post_data,
            has_post_data: flag(request, "hasPostData"),
            headers: RefCell::default(),
            redirect_chain,
            response: RefCell::default(),
            failure_text: RefCell::default(),
            from_memory_cache: Cell::new(false),
        }));
        this.update_headers(request.get("headers").unwrap_or(&Value::Null));
        this
    }
    /// `request.id`: the protocol's `requestId`; the requests of a redirect chain share it.
    pub fn id(&self) -> &str {
        &self.0.id
    }
    /// `request.url()`, with its fragment.
    pub fn url(&self) -> &str {
        &self.0.url
    }
    /// `request.method()`.
    pub fn method(&self) -> &str {
        &self.0.method
    }
    /// `request.resourceType()`: `document`, `image`, `script`, `fetch`, `other`…
    pub fn resource_type(&self) -> &str {
        &self.0.resource_type
    }
    /// `request.headers()`: names in lower case.
    pub fn headers(&self) -> IndexMap<String, String> {
        self.0.headers.borrow().clone()
    }
    /// `request.postData()`.
    pub fn post_data(&self) -> Option<&str> {
        self.0.post_data.as_deref()
    }
    /// `request.hasPostData()`: also when it is too long for `post_data`.
    pub fn has_post_data(&self) -> bool {
        self.0.has_post_data
    }
    /// `request.isNavigationRequest()`: for a frame's document.
    pub fn is_navigation_request(&self) -> bool {
        self.0.is_navigation_request
    }
    /// `request.frame()`: whose request it is; `None` for a worker's.
    pub fn frame(&self) -> Option<Rc<Frame>> {
        self.0.frame.clone()
    }
    /// `request.response()`.
    pub fn response(&self) -> Option<HTTPResponse> {
        self.0.response.borrow().clone()
    }
    /// `request.redirectChain()`: the requests that led to this one.
    pub fn redirect_chain(&self) -> Vec<HTTPRequest> {
        self.0.redirect_chain.borrow().clone()
    }
    /// `request.failure()?.errorText`: `net::ERR_FAILED`.
    pub fn failure(&self) -> Option<String> {
        self.0.failure_text.borrow().clone().filter(|t| !t.is_empty())
    }
    /// `request.isInterceptResolutionHandled()`: it was continued, answered or aborted.
    pub fn is_intercept_resolution_handled(&self) -> bool {
        self.0.handled.get()
    }

    /// `request.continue(overrides)`; `Default::default()` changes nothing. Like `respond` and `abort` it is sent now,
    /// and rejects when interception is not enabled or the request was handled already.
    pub fn continue_(&self, overrides: ContinueRequestOverrides) -> Async<()> {
        self.resolve("Fetch.continueRequest", |interception_id| {
            let post_data = overrides.post_data.filter(|p| !p.is_empty()).map(rt::base64::encode);
            let headers = overrides.headers.map(|h| headers_array(&h));
            Ok(json!({ "requestId": interception_id, "url": overrides.url, "method": overrides.method, "postData": post_data, "headers": headers }))
        })
    }
    /// `request.respond(response)`: answers it without the network.
    pub fn respond(&self, response: ResponseForRequest) -> Async<()> {
        self.resolve("Fetch.fulfillRequest", |interception_id| {
            // `responseHeaders` is an object in TS: a name keeps its place, and its last value list.
            let mut headers: IndexMap<String, Vec<String>> = IndexMap::new();
            for (name, value) in &response.headers {
                headers.entry(name.to_lowercase()).or_default().push(value.clone());
            }
            if let Some(t) = response.content_type.as_ref().filter(|t| !t.is_empty()) {
                headers.insert("content-type".into(), vec![t.clone()]);
            }
            if !response.body.is_empty() && !headers.contains_key("content-length") {
                headers.insert("content-length".into(), vec![response.body.len().to_string()]);
            }
            let flat: Vec<(String, String)> = headers.into_iter().flat_map(|(name, values)| values.into_iter().map(move |v| (name.clone(), v))).collect();
            let status = if response.status == 0 { 200 } else { response.status };
            let body = (!response.body.is_empty()).then(|| rt::base64::encode(&response.body));
            Ok(json!({
                "requestId": interception_id, "responseCode": status, "responsePhrase": status_text(status),
                "responseHeaders": headers_array(&flat), "body": body,
            }))
        })
    }
    /// `request.abort(errorCode)`: `failed`, `aborted`, `accessdenied`, `blockedbyclient`, `connectionrefused`,
    /// `internetdisconnected`, `namenotresolved`, `timedout`…
    pub fn abort(&self, error_code: &str) -> Async<()> {
        self.resolve("Fetch.failRequest", |interception_id| {
            let reason = ERROR_REASONS.iter().find(|r| r.to_lowercase() == error_code);
            let reason = reason.ok_or_else(|| Error::new(format!("Unknown error code: {error_code}")))?;
            Ok(json!({ "requestId": interception_id, "errorReason": reason }))
        })
    }
    fn resolve(&self, method: &'static str, params: impl FnOnce(&str) -> Result<Value>) -> Async<()> {
        let sent = (|| {
            ensure(self.0.interception_enabled, || "Request Interception is not enabled!".into())?;
            ensure(!self.0.handled.get(), || "Request is already handled!".into())?;
            // What never reaches the network cannot be held.
            if self.url().starts_with("data:") || self.0.from_memory_cache.get() {
                return Ok(None);
            }
            let id = self.0.interception_id.as_deref();
            let params = params(id.unwrap_or_default())?;
            self.0.handled.set(true);
            ensure(id.is_some(), || format!("HTTPRequest is missing _interceptionId needed for {method}"))?;
            Ok(self.client().map(|c| c.call(method, defined(params))))
        })();
        let answer = match sent {
            Ok(Some(a)) => a,
            Ok(None) => return Promise::resolved(Ok(())),
            Err(e) => return fail(e),
        };
        let request = self.clone();
        rt::spawn(async move {
            let Err(e) = answer.await else { return Ok(()) };
            if method != "Fetch.failRequest" {
                request.0.handled.set(false);
            }
            // The page may have closed, or given up on the request: only a mistake in what was sent is told.
            let original = e.downcast_ref::<ProtocolError>().map(|p| p.original_message.as_str()).unwrap_or_default();
            let ours = ["Invalid header", "Unsafe header", "Expected \"header\"", "invalid argument"].iter().any(|m| original.contains(m));
            if ours { Err(e) } else { Ok(()) }
        })
    }

    pub(crate) fn client(&self) -> Option<Rc<CdpCDPSession>> {
        self.0.client.borrow().clone()
    }
    pub(crate) fn set_client(&self, client: &Rc<CdpCDPSession>) {
        let _old = self.0.client.replace(Some(client.clone()));
    }
    pub(crate) fn update_headers(&self, headers: &Value) {
        let mut own = self.0.headers.borrow_mut();
        for (name, value) in headers.as_object().into_iter().flatten() {
            own.insert(name.to_lowercase(), rt::json::string(value));
        }
    }
    pub(crate) fn chain(&self) -> Rc<RefCell<Vec<HTTPRequest>>> {
        self.0.redirect_chain.clone()
    }
    pub(crate) fn set_response(&self, response: &HTTPResponse) {
        *self.0.response.borrow_mut() = Some(response.clone());
    }
    pub(crate) fn set_failure(&self, text: &str) {
        *self.0.failure_text.borrow_mut() = Some(text.to_owned());
    }
    pub(crate) fn from_memory_cache(&self) -> bool {
        self.0.from_memory_cache.get()
    }
    pub(crate) fn set_from_memory_cache(&self, value: bool) {
        self.0.from_memory_cache.set(value);
    }
    pub(crate) fn enqueue_intercept_action(&self, action: InterceptAction) {
        self.0.actions.borrow_mut().push(action);
    }
    /// `finalizeInterceptions`: the `request` listeners, one after the other.
    pub(crate) fn finalize_interceptions(&self) {
        let actions = self.0.actions.take();
        if !actions.is_empty() {
            rt::spawn(async move {
                for action in actions {
                    action().await;
                }
            })
            .detach();
        }
    }
}
fn headers_array(headers: &[(String, String)]) -> Value {
    headers.iter().map(|(name, value)| json!({ "name": name, "value": value })).collect()
}
/// `STATUS_TEXTS`, which is not quite Node's list.
fn status_text(status: i64) -> Option<&'static str> {
    match status {
        306 => Some("Switch Proxy"),
        418 => Some("I'm a teapot"),
        509 => None,
        _ => rt::http::status_text(status),
    }
}
const ERROR_REASONS: [&str; 14] = [
    "Failed",
    "Aborted",
    "AccessDenied",
    "AddressUnreachable",
    "BlockedByClient",
    "BlockedByResponse",
    "ConnectionAborted",
    "ConnectionClosed",
    "ConnectionFailed",
    "ConnectionRefused",
    "ConnectionReset",
    "InternetDisconnected",
    "NameNotResolved",
    "TimedOut",
];

#[cfg(test)]
#[path = "http_request_test.rs"]
mod http_request_test;
