//! Port of apps/daemon/src/devices/ws-routes.ts: the devices WebSocket relay (devices spec §8), `/ws-device/:hostId/*` to the host's hub,
//! on the desktops' model: a child context under the root WebSocket plugin, `?token=` checked after the upgrade (close 1008). Viewing needs
//! a live lease on the host; the hub proxy (`hub_proxy.rs`) owns the allowlist, back-pressure and the controller handoff on the first input
//! frame.
use super::hub_proxy::HubProxy;
use fastify::Fastify;
use orq_devices_3::devices::service::DeviceService;
use std::rc::Rc;
use ws::WebSocket;

/// True when the token (the `?token=` query value) is a valid credential. The socket is the accepted connection, so the caller can close it
/// when that credential is revoked.
pub type AuthorizeDeviceSocket = Rc<dyn Fn(Option<&str>, &WebSocket) -> bool>;

/// What [`register_device_ws_routes`] needs.
#[derive(Clone)]
pub struct DeviceWsDeps {
    pub authorize: AuthorizeDeviceSocket,
    /// The running service, or `None` while the plugin is off (read per connection).
    pub devices: Rc<dyn Fn() -> Option<Rc<DeviceService>>>,
    pub hub_proxy: Rc<dyn Fn() -> Rc<dyn HubProxy>>,
}

/// The WebSocket route (`device_routes::socket`).
const DEVICE_WS_ROUTE: &str = "/ws-device/:hostId/*";

/// Register the relay on a child context (`Fastify::register_websocket` already loaded on `app`).
pub async fn register_device_ws_routes(app: &Fastify, deps: DeviceWsDeps) -> rt::Result<()> {
    todo!()
}
