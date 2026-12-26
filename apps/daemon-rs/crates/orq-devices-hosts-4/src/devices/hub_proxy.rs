//! Port of apps/daemon/src/devices/hub-proxy.ts
//!
//! Allowlists adapted from T3 Code (MIT, Copyright 2026 T3 Tools Inc.): apps/server/src/device/DeviceHubProxy.ts
//!
//! The authenticated proxy to a device host's hub (devices spec §8): HTTP under `/api/devices/hosts/:hostId/hub/*`, WebSockets under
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
//!   input: control switches to the user at once (`DeviceService::user_input`, spec §7); watching never changes control;
//! - viewer activity: an open stream restarts the lease's idle clock and the host learns how many streams of a device are open (it may
//!   recycle a capture session nobody watches), the streams its stream gate reports open on a direct route (tailnet machines spec §4.5)
//!   counted too, and the gate's input reports switch control like proxied input.
use async_trait::async_trait;
use fastify::{Payload, Reply, Request};
use indexmap::IndexMap;
use rt::console::Logger;
use rt::time::Timer;
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use ws::WebSocket;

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
    async fn handle_http(&self, request: &Request, reply: &Reply, target: HubProxyTarget) -> rt::Result<Payload>;
    /// Relay an accepted, authenticated WebSocket to the target. Its listeners are attached before this returns.
    fn handle_web_socket(&self, socket: &WebSocket, request: &Request, target: HubProxyTarget) -> rt::Result<()>;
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
    /// The panel's input on a device: the user takes control at once (spec §7).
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
#[async_trait(?Send)]
impl HubProxy for RealHubProxy {
    async fn handle_http(&self, request: &Request, reply: &Reply, target: HubProxyTarget) -> rt::Result<Payload> {
        todo!()
    }
    fn handle_web_socket(&self, socket: &WebSocket, request: &Request, target: HubProxyTarget) -> rt::Result<()> {
        todo!()
    }
    fn direct_viewers(&self, host_id: &str, device_param: &str, count: i64) {
        todo!()
    }
    fn direct_input(&self, host_id: &str, device_param: &str) {
        todo!()
    }
}
