//! Port of apps/daemon/src/devices/direct/routes.ts: the routes a stream ticket offers, best first (tailnet machines spec §4.5 item
//! 1): the machine's own HTTPS name while its `tailscale serve` is up; its LAN addresses only for the desktop app (an HTTPS page
//! blocks plain `http`/`ws` as mixed content); the daemon's hub proxy always, last.
use orq_api_5::api_pkg::{DeviceStreamClient, DeviceStreamRoute, DeviceStreamRouteKind};
use orq_devices_1::devices::host::DeviceDirectStream;

/// The argument of [`stream_routes`].
#[derive(Clone, Copy)]
pub struct StreamRoutesInput<'a> {
    /// The host's direct routes (its stream gate running); `None`: none. Only its URLs are read.
    pub direct: Option<&'a DeviceDirectStream>,
    /// The machine the direct routes must identify as; `None`: the host is no machine (no direct route is offered).
    pub machine_id: Option<&'a str>,
    pub client: DeviceStreamClient,
    /// The hub proxy's base path for the host (`device_routes::hub(host_id, "")`).
    pub daemon_url: &'a str,
}

/// The routes to try, in order.
pub fn stream_routes(input: &StreamRoutesInput<'_>) -> Vec<DeviceStreamRoute> {
    let mut routes = Vec::new();
    if let (Some(direct), Some(_)) = (input.direct, input.machine_id) {
        if let Some(url) = direct.tailnet_url.as_ref().filter(|url| !url.is_empty()) {
            routes.push(DeviceStreamRoute { kind: DeviceStreamRouteKind::Tailnet, url: url.clone() });
        }
        if input.client == DeviceStreamClient::Desktop {
            routes.extend(direct.lan_urls.iter().map(|url| DeviceStreamRoute { kind: DeviceStreamRouteKind::Lan, url: url.clone() }));
        }
    }
    routes.push(DeviceStreamRoute { kind: DeviceStreamRouteKind::Daemon, url: input.daemon_url.to_owned() });
    routes
}
