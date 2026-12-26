//! Port of apps/daemon/src/devices/http-routes.ts: the devices HTTP routes (`device_routes`, devices spec §8, §10): state, hosts, leases,
//! the controller, the action log, kept screenshots, settings and setup jobs, and (phase 2) host drain, cache warms, the pool summary and
//! lease thumbnails, a lease's port forwards (tailnet machines spec §4.6), and the hub proxy, on both transports (the bearer hook gates
//! remote HTTP like every other route; the desktop app reaches the proxy on the unix socket through its loopback relay,
//! `apps/desktop/src/device-relay.ts`).
//!
//! While the plugin is off there is no service: `GET /api/devices` answers `enabled: false` with the default settings, everything else 409
//! `DEVICES_DISABLED`.
use super::hub_proxy::HubProxy;
use fastify::Fastify;
use orq_devices_3::devices::service::DeviceService;
use rt::console::Logger;
use std::rc::Rc;

/// What [`register_device_http_routes`] needs.
#[derive(Clone)]
pub struct DeviceHttpRoutesDeps {
    /// The running service, or `None` while the plugin is off (read per request).
    pub devices: Rc<dyn Fn() -> Option<Rc<DeviceService>>>,
    pub hub_proxy: Rc<dyn Fn() -> Rc<dyn HubProxy>>,
    /// `console` when `None`; only `error` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// The query string without `token` (the bearer never reaches a hub), with its `?`, or "".
pub fn hub_search(url: &str) -> String {
    todo!()
}

/// Registers the routes. The caller is `request.get::<CallerPrincipal>("principal")`, the user when absent.
pub fn register_device_http_routes(app: &Fastify, deps: DeviceHttpRoutesDeps) {
    todo!()
}
