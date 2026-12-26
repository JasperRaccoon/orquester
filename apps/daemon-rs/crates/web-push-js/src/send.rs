//! Sending: one `https` request, and what its answer means.
use crate::proxy::{Tunnel, Way};
use crate::{Payload, PushSubscription, RequestDetails, RequestOptions, generate_request_details, legacy_url};
use rt::events::Subscription;
use rt::http::{AgentChoice, HttpHeaders, validate_header_name, validate_header_value};
use rt::{Deferred, Error, ErrorClass, Result, https};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

/// `SendResult`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendResult {
    /// 200 to 299.
    pub status_code: u16,
    pub body: String,
    /// In lower case.
    pub headers: HttpHeaders,
}

/// `WebPushError`: a push service that answered with something else than a 2xx. 404 and 410 say the subscription is
/// gone. An [`Error`] made of one gives it back by `downcast_ref`, and its fields by `prop("statusCode")`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebPushError {
    pub message: String,
    pub status_code: u16,
    pub headers: HttpHeaders,
    pub body: String,
    pub endpoint: String,
}
impl WebPushError {
    /// `new WebPushError(message, statusCode, headers, body, endpoint)`.
    pub fn new(message: impl Into<String>, status_code: u16, headers: HttpHeaders, body: impl Into<String>, endpoint: impl Into<String>) -> Self {
        Self { message: message.into(), status_code, headers, body: body.into(), endpoint: endpoint.into() }
    }
}
impl ErrorClass for WebPushError {
    fn name(&self) -> Cow<'static, str> {
        "WebPushError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("statusCode".into(), self.status_code.into());
        m.insert("headers".into(), serde_json::to_value(&self.headers).unwrap_or_default());
        m.insert("body".into(), self.body.as_str().into());
        m.insert("endpoint".into(), self.endpoint.as_str().into());
        m
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["name", "statusCode", "headers", "body", "endpoint"]
    }
}

type Sent = Pin<Box<dyn Future<Output = Result<SendResult>>>>;
type Mock = Rc<dyn Fn(PushSubscription, Payload, RequestOptions) -> Sent>;
thread_local!(static MOCK: RefCell<Option<Mock>> = const { RefCell::new(None) });

/// `t.mock.method(webpush, "sendNotification", async (subscription, payload, options) => …)`: every
/// [`send_notification`] on this thread calls `f` instead, until `off()`.
pub fn mock_send_notification<F: Future<Output = Result<SendResult>> + 'static>(f: impl Fn(PushSubscription, Payload, RequestOptions) -> F + 'static) -> Subscription {
    MOCK.set(Some(Rc::new(move |s, p, o| Box::pin(f(s, p, o)))));
    Subscription::new(|| MOCK.set(None))
}

/// `sendNotification(subscription, payload, options)`. An answer that is no 2xx is a [`WebPushError`]; a connection
/// that fails is its own error (`ECONNREFUSED`…). As in the package, an answer cut short in its body leaves this
/// waiting for ever, unless `timeout` ends it first (`Socket timeout`).
pub async fn send_notification(subscription: &PushSubscription, payload: impl Into<Payload>, options: RequestOptions) -> Result<SendResult> {
    let mock = MOCK.with_borrow(Clone::clone);
    if let Some(mock) = mock {
        return mock(subscription.clone(), payload.into(), options).await;
    }
    send(generate_request_details(subscription, payload, options)?).await
}

async fn send(details: RequestDetails) -> Result<SendResult> {
    let url = legacy_url::parse(&details.endpoint)?;
    let port = match &url.port {
        // Digits, however many.
        Some(p) => Some(p.parse::<u16>().map_err(|_| bad_port(p))?),
        None => None,
    };
    if let Some(ms) = details.timeout.filter(|t| *t < 0) {
        let text = format!("The value of \"timeout\" is out of range. It must be a non-negative finite number. Received {ms}");
        return Err(Error::node("RangeError", "ERR_OUT_OF_RANGE", text));
    }
    let host = url.hostname.filter(|h| !h.is_empty()).unwrap_or_else(|| "localhost".into());
    let mut options = rt::http::RequestOptions {
        hostname: Some(host.clone()),
        port,
        path: url.path,
        method: Some(details.method.into()),
        agent: details.agent.map_or(AgentChoice::Global, Into::into),
        timeout: details.timeout,
        ..Default::default()
    };
    let mut tunneled = None;
    if let Some(proxy) = &details.proxy {
        let tunnel = Tunnel::new(proxy)?;
        // The request is made after the tunnel, so what would refuse it is asked first.
        if options.path.iter().flat_map(|p| p.chars()).any(|c| !('\u{21}'..='\u{ff}').contains(&c)) {
            return Err(Error::node("TypeError", "ERR_UNESCAPED_CHARACTERS", "Request path contains unescaped characters"));
        }
        for (name, value) in details.headers.iter() {
            validate_header_name(name, "Header name")?;
            validate_header_value(name, value)?;
        }
        // The name TLS asks for is the one of the `Host` header.
        let name = details.headers.iter().find(|(n, v)| n.eq_ignore_ascii_case("host") && !v.to_string().is_empty()).map(|(_, v)| v.to_string());
        let name = name.map_or_else(|| host.clone(), |n| n.split(':').next().unwrap_or_default().into());
        let way = tunnel.open(&host, port.unwrap_or(443)).await?;
        if let Way::Open(s) = &way {
            tunneled = Some(s.clone());
        }
        let way = RefCell::new(Some(way));
        options.agent = AgentChoice::Global;
        options.default_port = Some(443);
        options.create_connection = Some(Rc::new(move |_| Ok(way.take().ok_or_else(|| Error::new("the tunnel was used"))?.into_socket(&host, &name))));
    }
    options.headers = details.headers.into();

    let answer = Deferred::<Result<SendResult>>::new();
    let request = https::request(options)?;
    let (done, failed) = (answer.clone(), answer.clone());
    request.on_response(move |response| {
        let body = Rc::new(RefCell::new(String::new()));
        let text = body.clone();
        // Each chunk by itself: a character cut in two is lost.
        response.on_data(move |chunk| text.borrow_mut().push_str(&String::from_utf8_lossy(chunk)));
        let (done, endpoint, message) = (done.clone(), details.endpoint.clone(), response.downgrade());
        response.on_end(move || {
            let Some(response) = message.upgrade() else { return };
            let (status_code, headers, body) = (response.status_code(), (*response.headers()).clone(), body.take());
            done.resolve(if (200..=299).contains(&status_code) {
                Ok(SendResult { status_code, body, headers })
            } else {
                Err(WebPushError::new("Received unexpected response code", status_code, headers, body, endpoint.clone()).into())
            });
        });
    });
    request.on_error(move |error| {
        failed.reject(error.clone());
    });
    let idle = {
        let r = request.clone();
        move || r.destroy_with(Error::new("Socket timeout"))
    };
    // Under a tunnel the idle connection is the one to the proxy.
    let idle = match tunneled.zip(details.timeout) {
        Some((s, ms)) => {
            s.set_timeout(ms);
            s.on_timeout(idle)
        }
        None => request.on_timeout(idle),
    };
    match details.body {
        Some(body) => request.end_with(body),
        None => request.end(),
    };
    let answer = answer.promise().await;
    // It holds the request.
    idle.off();
    answer
}

fn bad_port(port: &str) -> Error {
    Error::node("RangeError", "ERR_SOCKET_BAD_PORT", format!("Port should be >= 0 and < 65536. Received type string ('{port}')."))
}
