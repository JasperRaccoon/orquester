//! Port of apps/daemon/src/devices/ws-routes.ts: the devices WebSocket relay (devices spec §8), `/ws-device/:hostId/*` to the host's hub,
//! on the desktops' model: a child context under the root WebSocket plugin, `?token=` checked after the upgrade (close 1008). Viewing needs
//! a live lease on the host; the hub proxy (`hub_proxy.rs`) owns the allowlist, back-pressure and the controller handoff on the first input
//! frame.
use super::http_routes::hub_search;
use super::hub_proxy::{HubProxy, HubProxyTarget};
use fastify::{Fastify, Request};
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
    let deps = Rc::new(deps);
    let _ = app.register(move |instance| async move {
        instance.get_ws(DEVICE_WS_ROUTE, move |socket, request| {
            let served = serve(&deps, &socket, &request);
            async { served }
        });
        Ok(())
    });
    Ok(())
}

fn serve(deps: &DeviceWsDeps, socket: &WebSocket, request: &Request) -> rt::Result<()> {
    if !(deps.authorize)(request.query_str("token").as_deref(), socket) {
        return socket.close_with(1008, "unauthorized");
    }
    let Some(service) = (deps.devices)() else { return socket.close_with(1011, "device simulators are off") };
    let host_id = request.param("hostId").to_owned();
    if service.hosts.get(&host_id).is_none() {
        return socket.close_with(1011, "unknown device host");
    }
    if !service.host_has_lease(&host_id) {
        return socket.close_with(1008, "no leased device on this host");
    }
    let Some(origin) = service.hub_origin(&host_id).filter(|origin| !origin.is_empty()) else {
        return socket.close_with(1013, "device hub not running");
    };
    let target = HubProxyTarget {
        origin,
        hub_path: format!("/{}", request.param("*")),
        search: hub_search(&request.url()),
        token: service.hub_token(&host_id),
        host_id,
    };
    (deps.hub_proxy)().handle_web_socket(socket, request, target)
}

#[cfg(test)]
#[path = "ws_routes_test.rs"]
mod ws_routes_test;
