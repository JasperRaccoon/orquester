//! Port of apps/daemon/src/devices/hub-proxy.ts
//!
//! Allowlists adapted from T3 Code (MIT, Copyright 2026 T3 Tools Inc.): apps/server/src/device/DeviceHubProxy.ts
//!
//! The authenticated proxy to a device host's hub: HTTP under `/api/devices/hosts/:hostId/hub/*`, WebSockets under
//! `/ws-device/:hostId/*`. The routes (`http_routes.rs`, `ws_routes.rs`) authenticate, find the host, its loopback hub origin and token,
//! and hand the request here with the hub path. This module owns:
//!
//! - the allowlists (`direct/hub_paths.rs`, the same as the stream gate's on the owner's machines): only the paths the Device panel uses;
//!   serve-sim's grid start is the box host's own call, never a client's; everything else 404, a method off the path's list 405;
//! - the device check: a `?device=` (or a helper path's UDID) must name a device leased on the host;
//! - headers: only an allowlist goes upstream (no cookie, authorization, dpop, forwarding or client token), `Host` and `Origin` become
//!   the hub's, the hub's own token is added as `Authorization: Bearer` (expo-device-hub `--require-token`), client token subprotocols
//!   are dropped; responses carry `Cache-Control: no-store, no-transform` and never set cookies;
//! - the MJPEG still-frame repeat (`mjpeg_still_frame.rs`);
//! - WebSocket relaying with 8 MiB back-pressure each way (as `desktops/ws_routes.rs`);
//! - control: an input frame (serve-sim helper messages, serve-emu gestures; not serve-emu's `reset-video`) or a fold is the user's
//!   input: control switches to the user at once (`DeviceService::user_input`); watching never changes control;
//! - viewer activity: an open stream restarts the lease's idle clock and the host learns how many streams of a device are open (it may
//!   recycle a capture session nobody watches), the streams its stream gate reports open on a direct route
//!   counted too, and the gate's input reports switch control like proxied input.
use super::direct::hub_paths::{
    FORWARDED_REQUEST_HEADERS, FORWARDED_RESPONSE_HEADERS, HubDeviceWhere, HubWsControl, HubWsRoute, hub_device_of, is_reset_video_text,
    is_token_subprotocol, match_hub_http_route, match_hub_ws_route,
};
use super::mjpeg_still_frame::repeat_still_frame;
use async_trait::async_trait;
use bytes::Bytes;
use fastify::{Payload, Reply, Request};
use indexmap::IndexMap;
use rt::console::Logger;
use rt::http::{self, HttpHeaders, RequestOptions};
use rt::stream::Readable;
use rt::time::{Timer, set_interval};
use rt::url::{Url, UrlSearchParams};
use rt::{Result, https, str16};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use ws::{ClientOptions, PerMessageDeflate, ReadyState, SendOptions, WebSocket};

/// Where one proxied request goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubProxyTarget {
    pub host_id: String,
    /// The hub's loopback origin (`http://127.0.0.1:<port>`; a box host's `forward_to_host` port).
    pub origin: String,
    /// The hub path after the prefix, with a leading `/` (`/vendor/serve-emu/ws`).
    pub hub_path: String,
    /// The query string to forward (the `token` already removed), with its `?`, or "".
    pub search: String,
    /// The hub's session token (`DeviceHost::hub_token`), sent upstream as a bearer; `None`: none.
    pub token: Option<String>,
}

/// The proxy the device routes hand requests to.
#[async_trait(?Send)]
pub trait HubProxy {
    /// Answer one HTTP request (any method) for the target. The route returns what this returns (`Payload::Pending` when the client is
    /// gone).
    async fn handle_http(&self, request: &Request, reply: &Reply, target: HubProxyTarget) -> Result<Payload>;
    /// Relay an accepted, authenticated WebSocket to the target. Its listeners are attached before this returns.
    fn handle_web_socket(&self, socket: &WebSocket, request: &Request, target: HubProxyTarget) -> Result<()>;
    /// How many streams of a device the host's stream gate has open on its direct routes (it reports them over its control channel,
    /// `direct/machine_gate.rs`): counted with the proxied ones, and the lease's idle clock restarts while any is open.
    fn direct_viewers(&self, host_id: &str, device_param: &str, count: i64);
    /// The stream gate saw the panel's input on a device (a direct route): the user takes control, as through the proxy.
    fn direct_input(&self, host_id: &str, device_param: &str);
}

/// What [`create_hub_proxy`] needs. The functions take `(host_id, device_param)`.
#[derive(Clone)]
pub struct HubProxyDeps {
    /// The id of the live lease on a device (its id or stream `device` parameter) of the host, or `None`.
    pub lease_on_device: Rc<dyn Fn(&str, &str) -> Option<String>>,
    /// The panel's input on a device: the user takes control at once.
    pub user_input: Rc<dyn Fn(&str, &str)>,
    /// `(lease_id)`: a stream of the lease's device is being watched, so its idle clock restarts.
    pub viewer_active: Rc<dyn Fn(&str)>,
    /// `(host_id, device_param, count)`: how many streams of a device are open now.
    pub viewers_changed: Option<Rc<dyn Fn(&str, &str, i64)>>,
    pub logger: Rc<dyn Logger>,
}

/// Above this many bytes queued toward one side, the other side is paused.
const HUB_SEND_HWM: usize = 8 * 1024 * 1024;
const PENDING_MAX_BYTES: usize = 8 * 1024 * 1024;
const PENDING_MAX_MSGS: usize = 512;
/// How often an open stream restarts its lease's idle clock.
const VIEWER_TOUCH_MS: i64 = 60_000;
const UPSTREAM_OPEN_TIMEOUT_MS: i64 = 10_000;
const UPSTREAM_MAX_PAYLOAD: i64 = 64 * 1024 * 1024;
const MULTIPART: &str = "multipart/x-mixed-replace";

/// What the client sends upstream: allowlisted headers, the hub's Origin when one was sent, the hub's bearer.
fn upstream_headers(request: &Request, target: &HubProxyTarget) -> HttpHeaders {
    let mut out = HttpHeaders::new();
    for name in FORWARDED_REQUEST_HEADERS {
        if let Some(value) = request.header(name) {
            out.set(*name, value);
        }
    }
    // serve-emu refuses mutations whose Origin differs from the request's own.
    if request.header("origin").is_some() {
        out.set("origin", target.origin.as_str());
    }
    if let Some(token) = target.token.as_deref().filter(|token| !token.is_empty()) {
        out.set("authorization", format!("Bearer {token}"));
    }
    out
}

/// The response headers the client sees.
fn downstream_headers(headers: &HttpHeaders) -> HttpHeaders {
    let mut out = HttpHeaders::new();
    for name in FORWARDED_RESPONSE_HEADERS {
        if let Some(value) = headers.get(name) {
            out.set(*name, value);
        }
    }
    if is_multipart(&out) {
        out.remove("content-length");
    }
    // Long-lived MJPEG and AVCC responses must not be buffered or recompressed on the way.
    out.set("cache-control", "no-store, no-transform");
    out.set("x-content-type-options", "nosniff");
    out
}

fn is_multipart(headers: &HttpHeaders) -> bool {
    headers.get("content-type").is_some_and(|value| value.starts_with(MULTIPART))
}

fn refuse(reply: &Reply, status: i64, code: &str, message: &str) -> Result<Payload> {
    reply.code(status).header("cache-control", "no-store").send(json!({ "code": code, "message": message }))
}

/// The proxy over real HTTP and WebSocket connections to the hubs.
pub fn create_hub_proxy(deps: HubProxyDeps) -> Rc<dyn HubProxy> {
    Rc::new_cyclic(|this| RealHubProxy { this: this.clone(), deps, viewers: RefCell::default(), direct: RefCell::default() })
}

/// `(host_id, device_param)`.
type DeviceKey = (String, String);

/// Streams open on a host's direct routes, as its gate last reported.
struct DirectViewers {
    count: i64,
    /// Restarts the lease's idle clock.
    timer: Timer,
}

struct RealHubProxy {
    this: Weak<Self>,
    deps: HubProxyDeps,
    /// Proxied streams open per device.
    viewers: RefCell<IndexMap<DeviceKey, i64>>,
    direct: RefCell<IndexMap<DeviceKey, DirectViewers>>,
}
impl RealHubProxy {
    /// Proxied and direct streams of a device together: what its host learns.
    fn total(&self, key: &DeviceKey) -> i64 {
        let proxied = self.viewers.borrow().get(key).copied().unwrap_or(0);
        proxied + self.direct.borrow().get(key).map_or(0, |direct| direct.count)
    }

    fn viewers_changed(&self, key: &DeviceKey) {
        if let Some(viewers_changed) = &self.deps.viewers_changed {
            viewers_changed(&key.0, &key.1, self.total(key));
        }
    }

    /// A stream of a device opened: count it, touch its lease now and while it stays open. Returns the close.
    fn watch(&self, host_id: &str, device: &str, lease_id: &str) -> Rc<dyn Fn()> {
        let key: DeviceKey = (host_id.to_owned(), device.to_owned());
        *self.viewers.borrow_mut().entry(key.clone()).or_insert(0) += 1;
        (self.deps.viewer_active)(lease_id);
        self.viewers_changed(&key);
        let (viewer_active, lease_id) = (self.deps.viewer_active.clone(), lease_id.to_owned());
        let timer = set_interval(VIEWER_TOUCH_MS, move || viewer_active(&lease_id)).unref();
        let (proxy, done) = (self.this.clone(), Cell::new(false));
        Rc::new(move || {
            if done.replace(true) {
                return;
            }
            timer.clear();
            let Some(proxy) = proxy.upgrade() else { return };
            {
                let mut viewers = proxy.viewers.borrow_mut();
                let left = (viewers.get(&key).copied().unwrap_or(1) - 1).max(0);
                if left == 0 {
                    viewers.shift_remove(&key);
                } else {
                    viewers.insert(key.clone(), left);
                }
            }
            proxy.viewers_changed(&key);
        })
    }
}
#[async_trait(?Send)]
impl HubProxy for RealHubProxy {
    async fn handle_http(&self, request: &Request, reply: &Reply, target: HubProxyTarget) -> Result<Payload> {
        let Some(found) = match_hub_http_route(&target.hub_path) else {
            return refuse(reply, 404, "NOT_FOUND", "This hub path is not available through Orquester.");
        };
        let (route, method) = (found.route, request.method());
        if !route.methods.contains(&method.as_str()) {
            reply.header("allow", route.methods.join(", "));
            return refuse(reply, 405, "METHOD_NOT_ALLOWED", &format!("{method} is not allowed on this hub path."));
        }
        let device = hub_device_of(&found, &target.search);
        if route.device != HubDeviceWhere::None && device.is_none() {
            return refuse(reply, 400, "INVALID_ARGUMENT", "Name the device (`device`).");
        }
        let lease = device.as_deref().and_then(|device| (self.deps.lease_on_device)(&target.host_id, device));
        if device.is_some() && lease.is_none() {
            return refuse(reply, 404, "DEVICE_NOT_LEASED", "That device is not leased on this host.");
        }
        if let Some(device) = device.as_deref().filter(|_| route.input && method == "POST") {
            (self.deps.user_input)(&target.host_id, device);
        }

        let url = Url::parse_with_base(&format!("{}{}", target.hub_path, target.search), &target.origin)?;
        let options = RequestOptions { method: Some(method.clone()), headers: upstream_headers(request, &target).into(), ..Default::default() };
        let upstream = match url.protocol() {
            "https:" => https::request_url(url.href(), options)?,
            _ => http::request_url(url.href(), options)?,
        };
        // The client went away before the answer finished: stop the upstream request too.
        let (raw, gone) = (reply.raw().clone(), upstream.clone());
        reply.raw().once_close(move || {
            if !raw.writable_finished() {
                gone.destroy();
            }
        });
        let answered = upstream.response();
        match request.body().stream().filter(|_| method != "GET" && method != "HEAD") {
            Some(body) => _ = body.pipe(&upstream),
            None => upstream.end(),
        }

        let response = match answered.await {
            Ok(response) => response,
            Err(error) => {
                // The client went away (`request.raw()` is no sign of it: a request whose body was read is destroyed too).
                if reply.sent() || reply.raw().destroyed() {
                    return Ok(Payload::Pending);
                }
                self.deps.logger.warn(&format!("[devices] hub {} did not answer {} {}", target.host_id, target.hub_path, error.message()));
                return refuse(reply, 502, "UNAVAILABLE", "The device hub did not answer.");
            }
        };
        let headers = downstream_headers(&response.headers());
        let status = i64::from(response.status_code());
        let stream: Readable =
            if is_multipart(&headers) { response.pipe(&repeat_still_frame()).into() } else { response.as_readable().clone() };
        if let (Some(device), Some(lease)) = (&device, &lease)
            && route.stream
            && status < 300
        {
            let unwatch = self.watch(&target.host_id, device, lease);
            let on_reply = unwatch.clone();
            reply.raw().once_close(move || on_reply());
            response.once_close(move || unwatch());
        }
        let answer = stream.clone();
        response.once_error(move |_| answer.destroy());
        let upstream_body = response.clone();
        reply.raw().once_close(move || upstream_body.destroy());
        reply.code(status).headers(headers).send(stream)
    }

    fn handle_web_socket(&self, socket: &WebSocket, request: &Request, target: HubProxyTarget) -> Result<()> {
        let Some(route) = match_hub_ws_route(&target.hub_path) else {
            return socket.close_with(1008, "hub path not available");
        };
        let device = UrlSearchParams::parse(&target.search).get("device").filter(|device| !device.is_empty()).map(str::to_owned);
        let leased = device.and_then(|device| {
            let lease = (self.deps.lease_on_device)(&target.host_id, &device)?;
            Some((device, lease))
        });
        let Some((device, lease)) = leased else { return socket.close_with(1008, "device not leased") };

        let relay = Rc::new(HubRelay {
            deps: self.deps.clone(),
            socket: socket.clone(),
            upstream: RefCell::default(),
            route,
            unwatch: self.watch(&target.host_id, &device, &lease),
            host_id: target.host_id.clone(),
            device,
            closed: Cell::new(false),
            upstream_open: Cell::new(false),
            client_paused: Cell::new(false),
            upstream_paused: Cell::new(false),
            pending: RefCell::default(),
            pending_bytes: Cell::new(0),
        });
        // Attached synchronously: messages that arrive before a listener exists are dropped.
        let (on_message, on_close, on_error) = (relay.clone(), relay.clone(), relay.clone());
        socket.on_message(move |data, binary| on_message.client_message(data, binary));
        socket.on_close(move |_, _| on_close.close_both(1000, "client closed"));
        socket.on_error(move |_| on_error.close_both(1011, "client error"));

        let requested = request.header("sec-websocket-protocol").unwrap_or_default();
        let protocols =
            requested.split(',').map(str16::trim).filter(|entry| !entry.is_empty() && !is_token_subprotocol(entry)).map(str::to_owned).collect();
        let mut url = Url::parse_with_base(&format!("{}{}", target.hub_path, target.search), &target.origin)?;
        url.set_protocol(if url.protocol() == "https:" { "wss:" } else { "ws:" });
        let mut headers = HttpHeaders::new();
        if let Some(token) = target.token.as_deref().filter(|token| !token.is_empty()) {
            headers.set("authorization", format!("Bearer {token}"));
        }
        headers.set("origin", target.origin.as_str());
        let options = ClientOptions {
            protocols,
            headers: headers.into(),
            per_message_deflate: PerMessageDeflate::Off,
            handshake_timeout: Some(UPSTREAM_OPEN_TIMEOUT_MS),
            max_payload: Some(UPSTREAM_MAX_PAYLOAD),
            ..Default::default()
        };
        relay.follow(WebSocket::new(url.href(), options)?);
        Ok(())
    }

    fn direct_viewers(&self, host_id: &str, device_param: &str, count: i64) {
        let key: DeviceKey = (host_id.to_owned(), device_param.to_owned());
        let before = self.direct.borrow().get(&key).map(|direct| (direct.count, direct.timer.clone()));
        let next = count.max(0);
        if before.as_ref().map_or(0, |(count, _)| *count) == next {
            return;
        }
        if let Some((_, timer)) = &before {
            timer.clear();
        }
        if next == 0 {
            self.direct.borrow_mut().shift_remove(&key);
        } else {
            let (deps, of) = (self.deps.clone(), key.clone());
            let touch = move || {
                if let Some(lease) = (deps.lease_on_device)(&of.0, &of.1) {
                    (deps.viewer_active)(&lease);
                }
            };
            let timer = set_interval(VIEWER_TOUCH_MS, touch.clone()).unref();
            self.direct.borrow_mut().insert(key.clone(), DirectViewers { count: next, timer });
            if before.is_none() {
                touch();
            }
        }
        self.viewers_changed(&key);
    }

    fn direct_input(&self, host_id: &str, device_param: &str) {
        if (self.deps.lease_on_device)(host_id, device_param).is_some() {
            (self.deps.user_input)(host_id, device_param);
        }
    }
}

/// One client WebSocket relayed to its hub.
struct HubRelay {
    deps: HubProxyDeps,
    socket: WebSocket,
    upstream: RefCell<Option<WebSocket>>,
    route: &'static HubWsRoute,
    host_id: String,
    device: String,
    unwatch: Rc<dyn Fn()>,
    closed: Cell<bool>,
    upstream_open: Cell<bool>,
    client_paused: Cell<bool>,
    upstream_paused: Cell<bool>,
    /// What the client sent before the hub's socket opened, bounded.
    pending: RefCell<Vec<(Bytes, bool)>>,
    pending_bytes: Cell<usize>,
}
impl HubRelay {
    fn close_both(&self, code: u16, reason: &str) {
        if self.closed.replace(true) {
            return;
        }
        (self.unwatch)();
        _ = self.socket.close_with(code, reason);
        let upstream = self.upstream.borrow().clone();
        if let Some(upstream) = upstream {
            if upstream.ready_state() == ReadyState::Connecting {
                upstream.terminate();
            } else {
                upstream.close();
            }
        }
    }

    fn client_message(self: &Rc<Self>, data: &Bytes, binary: bool) {
        if self.closed.get() {
            return;
        }
        let watching = self.route.control == Some(HubWsControl::ResetVideo) && !binary && is_reset_video_text(&String::from_utf8_lossy(data));
        if !watching {
            // Input: the panel touched or typed, so the user takes control.
            if (self.deps.lease_on_device)(&self.host_id, &self.device).is_none() {
                self.close_both(1008, "device not leased");
                return;
            }
            (self.deps.user_input)(&self.host_id, &self.device);
        }
        if self.upstream_open.get() {
            self.write_upstream(data.clone(), binary);
            return;
        }
        self.pending_bytes.set(self.pending_bytes.get() + data.len());
        self.pending.borrow_mut().push((data.clone(), binary));
        let messages = self.pending.borrow().len();
        if messages > PENDING_MAX_MSGS || self.pending_bytes.get() > PENDING_MAX_BYTES {
            self.close_both(1011, "device buffer overflow");
        }
    }

    /// Client → hub: pause the client above the HWM until the hub side drains.
    fn write_upstream(self: &Rc<Self>, data: Bytes, binary: bool) {
        let Some(upstream) = self.upstream.borrow().clone() else { return };
        let (relay, drained) = (self.clone(), upstream.clone());
        _ = upstream.send_cb(data, SendOptions::binary(binary), move |_| {
            if relay.client_paused.get() && !relay.closed.get() && drained.buffered_amount() <= HUB_SEND_HWM {
                relay.client_paused.set(false);
                relay.socket.resume();
            }
        });
        if !self.client_paused.get() && upstream.buffered_amount() > HUB_SEND_HWM {
            self.client_paused.set(true);
            self.socket.pause();
        }
    }

    /// `upstream` is the hub's socket from here on.
    fn follow(self: &Rc<Self>, upstream: WebSocket) {
        *self.upstream.borrow_mut() = Some(upstream.clone());
        let relay = self.clone();
        upstream.on_open(move || {
            if relay.closed.get() {
                return;
            }
            relay.upstream_open.set(true);
            for (data, binary) in relay.pending.take() {
                relay.write_upstream(data, binary);
            }
            relay.pending_bytes.set(0);
        });
        let (relay, hub) = (self.clone(), upstream.clone());
        upstream.on_message(move |data, binary| relay.hub_message(&hub, data, binary));
        let relay = self.clone();
        upstream.on_close(move |code, reason| {
            if !relay.upstream_open.get() {
                return relay.close_both(1011, "device hub unreachable");
            }
            let reason = String::from_utf8_lossy(reason);
            let reason = str16::slice(&reason, 0, 120);
            relay.close_both(close_code_for(code), if reason.is_empty() { "device stream closed" } else { &reason });
        });
        let relay = self.clone();
        upstream.on_unexpected_response(move |_, response| {
            response.resume();
            relay.close_both(1011, &format!("device hub refused ({})", response.status_code()));
        });
        let relay = self.clone();
        upstream.on_error(move |_| relay.close_both(1011, if relay.upstream_open.get() { "device stream error" } else { "device hub unreachable" }));
    }

    /// Hub → client: pause the hub side above the HWM; resume once the client flushed below it.
    fn hub_message(self: &Rc<Self>, upstream: &WebSocket, data: &Bytes, binary: bool) {
        if self.closed.get() {
            return;
        }
        let (relay, hub) = (self.clone(), upstream.clone());
        _ = self.socket.send_cb(data.clone(), SendOptions::binary(binary), move |_| {
            if relay.upstream_paused.get() && !relay.closed.get() && relay.socket.buffered_amount() <= HUB_SEND_HWM {
                relay.upstream_paused.set(false);
                hub.resume();
            }
        });
        if !self.upstream_paused.get() && self.socket.buffered_amount() > HUB_SEND_HWM {
            self.upstream_paused.set(true);
            upstream.pause();
        }
    }
}

/// A close code the client may receive (1005/1006 and reserved codes cannot be sent).
fn close_code_for(code: u16) -> u16 {
    match code {
        1000..=1003 | 1007..=1014 | 3000..=4999 => code,
        _ => 1000,
    }
}

#[cfg(test)]
#[path = "hub_proxy_test.rs"]
mod hub_proxy_test;
