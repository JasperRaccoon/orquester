//! Port of apps/daemon/src/devices/direct/hub-paths.mjs, for the daemon's hub proxy (`hub_proxy.rs`); the stream gate on the owner's
//! machines runs the JavaScript file itself (an asset): keep both the same.
//!
//! Allowlists adapted from T3 Code (MIT, Copyright 2026 T3 Tools Inc.): apps/server/src/device/DeviceHubProxy.ts
//!
//! The hub paths a viewer may reach, and the headers that may pass. Only the paths the Device panel uses: the device list, serve-sim
//! helper streams, input socket and screenshot, serve-emu socket, screenshot and fold. serve-sim's grid start is the box host's own
//! call, never a client's; shell or exec routes are never here.
use rt::json::{self, Value};
use rt::regex::Regex;
use rt::url::UrlSearchParams;

/// Where a hub path names its device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubDeviceWhere {
    /// Nowhere.
    None,
    /// The pattern's first group.
    Path,
    /// The `device` query parameter.
    Query,
}

/// One allowed HTTP path.
#[derive(Clone, Copy, Debug)]
pub struct HubHttpRoute {
    pub pattern: fn() -> &'static Regex,
    pub methods: &'static [&'static str],
    pub device: HubDeviceWhere,
    /// A long-lived video response (a viewer while open).
    pub stream: bool,
    /// Its POST changes the device (the user's input).
    pub input: bool,
}

/// An allowed HTTP path, matched ([`match_hub_http_route`]).
#[derive(Clone, Debug)]
pub struct HubHttpMatch {
    pub route: &'static HubHttpRoute,
    /// The pattern's first group, still percent-encoded; `None` without one.
    pub path_device: Option<String>,
}

/// A client message that is not input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubWsControl {
    /// serve-emu's `{"type":"reset-video"}`.
    ResetVideo,
}

/// One allowed WebSocket path: every client message is input, except its `control`.
#[derive(Clone, Copy, Debug)]
pub struct HubWsRoute {
    pub pattern: fn() -> &'static Regex,
    pub control: Option<HubWsControl>,
}

const READ: &[&str] = &["GET", "HEAD"];
const READ_POST: &[&str] = &["GET", "HEAD", "POST"];

pub static HUB_HTTP_ROUTES: &[HubHttpRoute] = &[
    HubHttpRoute { pattern: || rt::re!(r"^\/api\/devices$"), methods: READ, device: HubDeviceWhere::None, stream: false, input: false },
    HubHttpRoute {
        pattern: || rt::re!(r"^\/vendor\/serve-sim\/helper\/([^/]+)\/(?:stream\.mjpeg|stream\.avcc)$"),
        methods: READ,
        device: HubDeviceWhere::Path,
        stream: true,
        input: false,
    },
    // serve-sim screenshots the first booted simulator when `device` is missing: always name a leased one.
    HubHttpRoute {
        pattern: || rt::re!(r"^\/vendor\/serve-sim\/api\/screenshot$"),
        methods: &["POST"],
        device: HubDeviceWhere::Query,
        stream: false,
        input: false,
    },
    // serve-emu answers its screenshot to POST only (the panel's poll for browsers without WebCodecs).
    HubHttpRoute {
        pattern: || rt::re!(r"^\/vendor\/serve-emu\/api\/screenshot$"),
        methods: READ_POST,
        device: HubDeviceWhere::Query,
        stream: false,
        input: false,
    },
    HubHttpRoute { pattern: || rt::re!(r"^\/vendor\/serve-emu\/api\/fold$"), methods: READ_POST, device: HubDeviceWhere::Query, stream: false, input: true },
];

pub static HUB_WS_ROUTES: &[HubWsRoute] = &[
    HubWsRoute { pattern: || rt::re!(r"^\/vendor\/serve-sim\/helper\/ws$"), control: None },
    HubWsRoute { pattern: || rt::re!(r"^\/vendor\/serve-emu\/ws$"), control: Some(HubWsControl::ResetVideo) },
];

/// Request headers that may go upstream (everything else, cookies, credentials, forwarding, stays).
pub const FORWARDED_REQUEST_HEADERS: &[&str] =
    &["accept", "accept-language", "content-type", "content-length", "range", "if-none-match", "if-modified-since", "user-agent"];
/// Response headers that may come back.
pub const FORWARDED_RESPONSE_HEADERS: &[&str] =
    &["content-type", "content-length", "content-encoding", "content-range", "accept-ranges", "etag", "last-modified", "content-disposition"];

/// `TOKEN_SUBPROTOCOL.test(protocol)`: a subprotocol the hub reads as its token (`serve-sim.token.<t>`, `serve-emu.token.<t>`); a
/// client's never pass.
pub fn is_token_subprotocol(protocol: &str) -> bool {
    rt::re!(r"^serve-(?:sim|emu)\.token\.").test(protocol)
}

/// The HTTP route and its match for a hub path, or `None` when the path is not allowed.
pub fn match_hub_http_route(path: &str) -> Option<HubHttpMatch> {
    HUB_HTTP_ROUTES.iter().find_map(|route| {
        let found = (route.pattern)().exec(path)?;
        Some(HubHttpMatch { route, path_device: found.get(1).map(str::to_owned) })
    })
}

/// The WebSocket route for a hub path, or `None`.
pub fn match_hub_ws_route(path: &str) -> Option<&'static HubWsRoute> {
    HUB_WS_ROUTES.iter().find(|route| (route.pattern)().test(path))
}

/// The device a request names, from its query or its path; `None` when it names none (or names it unreadably).
pub fn hub_device_of(found: &HubHttpMatch, search: &str) -> Option<String> {
    match found.route.device {
        HubDeviceWhere::Path => rt::uri::decode_uri_component(found.path_device.as_deref().unwrap_or_default()).ok(),
        HubDeviceWhere::None => None,
        HubDeviceWhere::Query => UrlSearchParams::parse(search).get("device").filter(|device| !device.is_empty()).map(str::to_owned),
    }
}

/// serve-emu's `{"type":"reset-video"}`: a viewer's request for a key frame, not input.
pub fn is_reset_video_text(text: &str) -> bool {
    json::parse(text).is_ok_and(|value| value.get("type").and_then(Value::as_str) == Some("reset-video"))
}
