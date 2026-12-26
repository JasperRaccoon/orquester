//! `cdp/NetworkManager.ts` and `cdp/NetworkEventManager.ts`: makes requests and responses out of events that come in
//! any order and on two domains (`Network`, and `Fetch` when requests are intercepted).
use crate::connection::{CDPSession, CdpCDPSession};
use crate::errors::is_target_closed;
use crate::events::Subscriptions;
use crate::frame::Frame;
use crate::frame_manager::FrameManager;
use crate::http_request::HTTPRequest;
use crate::http_response::HTTPResponse;
use crate::value::{flag, text, text_or_empty};
use indexmap::IndexMap;
use rt::events::Emitter;
use rt::{Error, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::{Rc, Weak};

/// A response whose `ExtraInfo` is still to come, and what came after it.
struct QueuedEvents {
    response: Value,
    finished: Option<Value>,
    failed: Option<Value>,
}
/// What is known of a `requestId` so far.
#[derive(Default)]
struct Known {
    request: Option<HTTPRequest>,
    will_be_sent: Option<Value>,
    paused: Option<Value>,
    request_extra_info: VecDeque<Value>,
    response_extra_info: VecDeque<Value>,
    /// Redirects that wait for the `ExtraInfo` of the response that redirects.
    redirects: VecDeque<(Value, Option<String>)>,
    queued: Option<QueuedEvents>,
}

pub(crate) struct NetworkManager {
    this: Weak<Self>,
    frames: Weak<FrameManager>,
    enabled: bool,
    known: RefCell<HashMap<String, Known>>,
    interception: Cell<Option<bool>>,
    clients: RefCell<IndexMap<String, (Rc<CdpCDPSession>, Subscriptions)>>,
    pub(crate) request: Emitter<HTTPRequest>,
    pub(crate) request_served_from_cache: Emitter<HTTPRequest>,
    pub(crate) response: Emitter<HTTPResponse>,
    pub(crate) request_failed: Emitter<HTTPRequest>,
    pub(crate) request_finished: Emitter<HTTPRequest>,
}
type Client = Rc<CdpCDPSession>;
impl NetworkManager {
    pub(crate) fn new(frames: Weak<FrameManager>, enabled: bool) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            frames,
            enabled,
            known: RefCell::default(),
            interception: Cell::new(None),
            clients: RefCell::default(),
            request: Emitter::new(),
            request_served_from_cache: Emitter::new(),
            response: Emitter::new(),
            request_failed: Emitter::new(),
            request_finished: Emitter::new(),
        })
    }
    pub(crate) async fn add_client(&self, client: &Client) -> Result<()> {
        if !self.enabled || self.clients.borrow().contains_key(&client.id()) {
            return Ok(());
        }
        type Handler = fn(&NetworkManager, &Client, &Value);
        let handlers: [(&str, Handler); 9] = [
            ("Fetch.requestPaused", Self::on_request_paused),
            ("Fetch.authRequired", Self::on_auth_required),
            ("Network.requestWillBeSent", Self::on_request_will_be_sent),
            ("Network.requestWillBeSentExtraInfo", Self::on_request_extra_info),
            ("Network.requestServedFromCache", Self::on_request_served_from_cache),
            ("Network.responseReceived", Self::on_response_received),
            ("Network.loadingFinished", Self::on_loading_finished),
            ("Network.loadingFailed", Self::on_loading_failed),
            ("Network.responseReceivedExtraInfo", Self::on_response_extra_info),
        ];
        let subscriptions = Subscriptions::default();
        for (event, handler) in handlers {
            let (m, c) = (self.this.clone(), Rc::downgrade(client));
            subscriptions.add(client.events().on(event, move |params| {
                if let (Some(m), Some(c)) = (m.upgrade(), c.upgrade()) {
                    handler(&m, &c, params);
                }
            }));
        }
        let (m, id) = (self.this.clone(), client.id());
        subscriptions.add(client.events().disconnected.on(move |_| {
            let _client = m.upgrade().and_then(|m| m.clients.borrow_mut().shift_remove(&id));
        }));
        self.clients.borrow_mut().insert(client.id(), (client.clone(), subscriptions));
        let mut steps = vec![tolerant(client.call("Network.enable", Value::Null))];
        if self.interception.get().is_some() {
            steps.push(tolerant(client.call("Network.setCacheDisabled", json!({ "cacheDisabled": false }))));
        }
        steps.push(self.apply_interception(client));
        rt::promise::all(steps).await.map(drop)
    }
    /// `setRequestInterception(value)`: every request waits for its `request` listeners to say how it goes on.
    pub(crate) async fn set_request_interception(&self, value: bool) -> Result<()> {
        if self.interception.replace(Some(value)) == Some(value) {
            return Ok(());
        }
        let clients: Vec<Client> = self.clients.borrow().values().map(|(c, _)| c.clone()).collect();
        rt::promise::all(clients.iter().map(|c| self.apply_interception(c))).await.map(drop)
    }
    fn apply_interception(&self, client: &Client) -> crate::Async<()> {
        let Some(enabled) = self.interception.get() else { return rt::Promise::resolved(Ok(())) };
        let cache = client.call("Network.setCacheDisabled", json!({ "cacheDisabled": false }));
        let fetch = match enabled {
            true => client.call("Fetch.enable", json!({ "handleAuthRequests": true, "patterns": [{ "urlPattern": "*" }] })),
            false => client.call("Fetch.disable", Value::Null),
        };
        rt::spawn(async move { rt::promise::all([tolerant(cache), tolerant(fetch)]).await.map(drop) })
    }
    fn intercepts(&self) -> bool {
        self.interception.get() == Some(true)
    }
    fn known<T>(&self, id: &str, f: impl FnOnce(&mut Known) -> T) -> T {
        f(self.known.borrow_mut().entry(id.to_owned()).or_default())
    }
    fn request_of(&self, id: &str) -> Option<HTTPRequest> {
        self.known.borrow().get(id)?.request.clone()
    }
    fn frame(&self, event: &Value) -> Option<Rc<Frame>> {
        self.frames.upgrade()?.tree.frame(text(event, "frameId")?)
    }

    fn on_request_will_be_sent(&self, client: &Client, event: &Value) {
        let url = event.get("request").map(|r| text_or_empty(r, "url")).unwrap_or_default();
        // `data:` URLs are never paused.
        if !self.intercepts() || url.starts_with("data:") {
            return self.on_request(client, event, None, false);
        }
        let id = text_or_empty(event, "requestId");
        let paused = self.known(id, |k| {
            k.will_be_sent = Some(event.clone());
            k.paused.clone()
        });
        if let Some(paused) = paused {
            let event = with_headers_of(event.clone(), &paused);
            self.known(id, |k| k.will_be_sent = Some(event.clone()));
            self.on_request(client, &event, text(&paused, "requestId").map(str::to_owned), false);
            self.known(id, |k| k.paused = None);
        }
    }
    /// There are no credentials to give: Chromium does as it would.
    fn on_auth_required(&self, client: &Client, event: &Value) {
        let params = json!({ "requestId": event.get("requestId"), "authChallengeResponse": { "response": "Default" } });
        client.call("Fetch.continueWithAuth", params).detach();
    }
    fn on_request_paused(&self, client: &Client, event: &Value) {
        let fetch_id = text(event, "requestId").map(str::to_owned);
        let Some(id) = text(event, "networkId") else {
            // No network event will tell of it, but it can still be intercepted.
            let request = HTTPRequest::new(Some(client.clone()), self.frame(event), fetch_id, self.intercepts(), event, Rc::default());
            self.request.emit(&request);
            return request.finalize_interceptions();
        };
        let paused = event.get("request").unwrap_or(&Value::Null);
        let will_be_sent = self.known(id, |k| {
            // The requests of a redirect chain share their id: this may still be the one before.
            let same = |e: &Value| {
                let request = e.get("request").unwrap_or(&Value::Null);
                request.get("url") == paused.get("url") && request.get("method") == paused.get("method")
            };
            if !k.will_be_sent.as_ref().is_some_and(same) {
                k.will_be_sent = None;
                k.paused = Some(event.clone());
            }
            k.will_be_sent.clone()
        });
        if let Some(e) = will_be_sent {
            let e = with_headers_of(e, event);
            self.known(id, |k| k.will_be_sent = Some(e.clone()));
            self.on_request(client, &e, fetch_id, false);
        }
    }
    fn on_request(&self, client: &Client, event: &Value, fetch_id: Option<String>, from_memory_cache: bool) {
        let id = text_or_empty(event, "requestId");
        let mut chain = Rc::default();
        if let Some(redirect) = event.get("redirectResponse").filter(|r| !r.is_null()) {
            // The redirecting response comes before the request it led to, and needs its own `ExtraInfo` first.
            let mut extra = None;
            if flag(event, "redirectHasExtraInfo") {
                extra = self.known(id, |k| k.response_extra_info.pop_front());
                if extra.is_none() {
                    return self.known(id, |k| k.redirects.push_back((event.clone(), fetch_id)));
                }
            }
            // A page connected to late may have begun it before.
            if let Some(request) = self.request_of(id) {
                self.on_redirect(&request, redirect, extra.as_ref());
                chain = request.chain();
                if let Some(extra) = self.known(id, |k| k.request_extra_info.pop_front()) {
                    request.update_headers(extra.get("headers").unwrap_or(&Value::Null));
                }
            }
        }
        let request = HTTPRequest::new(Some(client.clone()), self.frame(event), fetch_id, self.intercepts(), event, chain);
        if let Some(extra) = self.known(id, |k| k.request_extra_info.pop_front()) {
            request.update_headers(extra.get("headers").unwrap_or(&Value::Null));
        }
        request.set_from_memory_cache(from_memory_cache);
        self.known(id, |k| k.request = Some(request.clone()));
        self.request.emit(&request);
        request.finalize_interceptions();
    }
    fn on_request_extra_info(&self, _: &Client, event: &Value) {
        let id = text_or_empty(event, "requestId");
        match self.request_of(id) {
            Some(request) => request.update_headers(event.get("headers").unwrap_or(&Value::Null)),
            None => self.known(id, |k| k.request_extra_info.push_back(event.clone())),
        }
    }
    fn on_request_served_from_cache(&self, client: &Client, event: &Value) {
        let id = text_or_empty(event, "requestId");
        match self.request_of(id) {
            Some(request) => request.set_from_memory_cache(true),
            // It was not paused, and will not be.
            None => {
                let will_be_sent = self.known(id, |k| k.will_be_sent.clone());
                if let Some(e) = will_be_sent {
                    self.on_request(client, &e, None, true);
                }
            }
        }
        if let Some(request) = self.request_of(id) {
            self.request_served_from_cache.emit(&request);
        }
    }
    fn on_redirect(&self, request: &HTTPRequest, payload: &Value, extra_info: Option<&Value>) {
        let response = HTTPResponse::new(request, payload, extra_info);
        request.set_response(&response);
        request.chain().borrow_mut().push(request.clone());
        response.resolve_body(Err(Error::new("Response body is unavailable for redirect responses")));
        self.known(request.id(), |k| k.request = None);
        self.response.emit(&response);
        self.request_finished.emit(request);
    }
    fn on_response(&self, event: &Value, extra_info: Option<&Value>) {
        // A file upload answers without a request.
        let Some(request) = self.request_of(text_or_empty(event, "requestId")) else { return };
        let payload = event.get("response").unwrap_or(&Value::Null);
        // What comes from the disk cache has the wrong one (crbug.com/1340398).
        let extra_info = extra_info.filter(|_| !flag(payload, "fromDiskCache"));
        let response = HTTPResponse::new(&request, payload, extra_info);
        request.set_response(&response);
        self.response.emit(&response);
    }
    fn on_response_received(&self, _: &Client, event: &Value) {
        let id = text_or_empty(event, "requestId");
        let wants_extra = self.request_of(id).is_some_and(|r| !r.from_memory_cache()) && flag(event, "hasExtraInfo");
        if !wants_extra {
            return self.on_response(event, None);
        }
        match self.known(id, |k| k.response_extra_info.pop_front()) {
            Some(extra) => self.on_response(event, Some(&extra)),
            None => self.known(id, |k| k.queued = Some(QueuedEvents { response: event.clone(), finished: None, failed: None })),
        }
    }
    fn on_response_extra_info(&self, client: &Client, event: &Value) {
        let id = text_or_empty(event, "requestId");
        if let Some((redirect, fetch_id)) = self.known(id, |k| k.redirects.pop_front()) {
            self.known(id, |k| k.response_extra_info.push_back(event.clone()));
            return self.on_request(client, &redirect, fetch_id, false);
        }
        let Some(queued) = self.known(id, |k| k.queued.take()) else {
            return self.known(id, |k| k.response_extra_info.push_back(event.clone()));
        };
        self.on_response(&queued.response, Some(event));
        if let Some(e) = &queued.finished {
            self.finished(client, e);
        }
        if let Some(e) = &queued.failed {
            self.failed(client, e);
        }
    }
    fn on_loading_finished(&self, client: &Client, event: &Value) {
        if !self.queue(event, |q, e| q.finished = Some(e)) {
            self.finished(client, event);
        }
    }
    fn on_loading_failed(&self, client: &Client, event: &Value) {
        if !self.queue(event, |q, e| q.failed = Some(e)) {
            self.failed(client, event);
        }
    }
    /// The end of a request waits for its response, when that waits for an `ExtraInfo`.
    fn queue(&self, event: &Value, put: fn(&mut QueuedEvents, Value)) -> bool {
        let mut known = self.known.borrow_mut();
        let queued = known.get_mut(text_or_empty(event, "requestId")).and_then(|k| k.queued.as_mut());
        queued.map(|q| put(q, event.clone())).is_some()
    }
    fn finished(&self, client: &Client, event: &Value) {
        if let Some(request) = self.ended(client, event) {
            self.request_finished.emit(&request);
        }
    }
    fn failed(&self, client: &Client, event: &Value) {
        if let Some(request) = self.ended(client, event) {
            request.set_failure(text_or_empty(event, "errorText"));
            self.request_failed.emit(&request);
        }
    }
    fn ended(&self, client: &Client, event: &Value) -> Option<HTTPRequest> {
        let id = text_or_empty(event, "requestId");
        // Some requests are never told of before they end (crbug.com/750469).
        let request = self.request_of(id)?;
        let _known = self.known.borrow_mut().remove(id);
        // The document of a frame in another process starts on its parent's session and ends on its own.
        request.set_client(client);
        if let Some(r) = request.response() {
            r.resolve_body(Ok(()));
        }
        Some(request)
    }
}
/// `#patchRequestEventHeaders`: the paused request knows more of its headers (`Accept`, `Origin`).
fn with_headers_of(mut event: Value, paused: &Value) -> Value {
    if let Some(Value::Object(headers)) = event.pointer_mut("/request/headers") {
        for (name, value) in paused.pointer("/request/headers").and_then(Value::as_object).into_iter().flatten() {
            headers.insert(name.clone(), value.clone());
        }
    }
    event
}
/// A target that cannot do this, or is gone, is no failure.
fn tolerant(answer: crate::Async<Value>) -> crate::Async<()> {
    rt::spawn(async move {
        match answer.await {
            Err(e) if !(is_target_closed(&e) || e.message().contains("Not supported") || e.message().contains("wasn't found")) => Err(e),
            _ => Ok(()),
        }
    })
}
