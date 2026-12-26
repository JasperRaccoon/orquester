//! Port of apps/daemon/src/tailnet/decide.ts: the tailnet service's decisions as pure functions, what one check of `tailscale serve`
//! should do about the daemon's HTTPS route and about each shared preview (spec 2026-11-22 §4.7.3–4). The service (`service.rs`)
//! gathers the facts, calls these, and runs what they answer.
//!
//! Ownership, the one rule: a route is Orquester's when it proxies to the daemon's live listener, or when it sits on the port and target
//! `tailnet.json` recorded Orquester creating. Any other route is another app's: it is never changed, removed or taken over (`Taken`).
use indexmap::IndexSet;
use orq_boxes_service_1::boxes::tailscale::local::{ProxyTarget, ServeRoute};

/// What the daemon's own route record says (`StoredTailnetHttps`, targets parsed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpsRecord {
    pub enabled: bool,
    pub port: u16,
    /// The target Orquester created the route with; `None` when unknown.
    pub target: Option<ProxyTarget>,
}

/// The argument of [`decide_https`].
#[derive(Clone, Copy, Debug)]
pub struct HttpsCheckInput<'a> {
    /// Tailscale runs, is signed in, and `tailscale serve status` could be read.
    pub serve_known: bool,
    /// The daemon's HTTP listener as a proxy target; `None` while the HTTP transport does not listen.
    pub live: Option<&'a ProxyTarget>,
    pub record: Option<&'a HttpsRecord>,
    /// This machine's serve routes (`parse_serve_routes`).
    pub routes: &'a [ServeRoute],
    /// Whether the recorded target still answers. Only read when the route on the recorded port still points at it and that is not the
    /// live listener; `None` when not probed.
    pub record_target_alive: Option<bool>,
}

rt::string_enum! {
    /// Why [`HttpsDecision::Create`] (re)creates the route.
    pub enum HttpsCreateReason { Missing = "missing", Stale = "stale" }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpsDecision {
    /// Nothing wanted and nothing serving the daemon.
    Off,
    /// Serve status could not be read: change nothing.
    Unknown,
    /// Wanted, but the daemon's HTTP transport is not listening: nothing to serve.
    HttpOff,
    /// A route on `port` proxies to the live daemon. `adopt`: record it as Orquester's (it was made outside this service, or moved).
    Serving { port: u16, adopt: bool },
    /// Wanted and missing, or Orquester's own route left pointing at a dead port: (re)create it on `port`.
    Create { port: u16, reason: HttpsCreateReason },
    /// Wanted, but `port` serves another app (`by`: its target, if it proxies). Nothing is changed.
    Taken { port: u16, by: Option<String> },
}

/// The daemon's HTTPS route: one check's decision.
pub fn decide_https(input: &HttpsCheckInput<'_>) -> HttpsDecision {
    todo!()
}

/// The argument of [`choose_https_port`].
#[derive(Clone, Copy, Debug)]
pub struct ChooseHttpsPortInput<'a> {
    pub record: Option<&'a HttpsRecord>,
    pub routes: &'a [ServeRoute],
    pub used_ports: &'a [u16],
    pub candidates: &'a [u16],
    /// Ports held by Orquester's shared previews.
    pub preview_ports: &'a IndexSet<u16>,
    pub record_target_alive: Option<bool>,
}

/// The HTTPS port to set the daemon up on: the recorded one when it is free (or is Orquester's own stale route), else the first
/// candidate no route uses. `None` when every candidate is taken.
pub fn choose_https_port(input: &ChooseHttpsPortInput<'_>) -> Option<u16> {
    todo!()
}

/// The argument of [`own_https_routes`].
#[derive(Clone, Copy, Debug)]
pub struct OwnHttpsRoutesInput<'a> {
    pub live: Option<&'a ProxyTarget>,
    pub record: Option<&'a HttpsRecord>,
    pub routes: &'a [ServeRoute],
}

/// The ports of the routes Orquester may remove when the owner turns the tailnet address off: those proxying to the live daemon, and the
/// recorded one while it still points at the recorded target.
pub fn own_https_routes(input: &OwnHttpsRoutesInput<'_>) -> Vec<u16> {
    todo!()
}

/// A shared preview as one check sees it.
#[derive(Clone, Copy, Debug)]
pub struct PreviewCheckInput<'a> {
    pub port: u16,
    /// The target Orquester created its route with.
    pub target: &'a ProxyTarget,
    pub routes: &'a [ServeRoute],
    /// Something answers on the target now.
    pub listening: bool,
    /// Consecutive earlier checks that found nothing listening.
    pub misses: i64,
}

/// Checks in a row a preview's port may be silent (a dev server restarting) before its share goes.
pub const PREVIEW_MISSES_BEFORE_REMOVAL: i64 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewDecision {
    /// Still served and listening.
    Keep,
    /// Nothing listened this time; count it.
    Miss { misses: i64 },
    /// The port stopped listening: remove Orquester's route and forget the share.
    Remove,
    /// The route is gone or now another app's: forget the share without touching serve config.
    Forget,
}

/// A shared preview: one check's decision.
pub fn decide_preview(input: &PreviewCheckInput<'_>) -> PreviewDecision {
    todo!()
}
