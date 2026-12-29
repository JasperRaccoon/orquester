//! Port of apps/daemon/src/tailnet/decide.ts: the tailnet service's decisions as pure functions, what one check of `tailscale serve`
//! should do about the daemon's HTTPS route and about each shared preview. The service (`service.rs`)
//! gathers the facts, calls these, and runs what they answer.
//!
//! Ownership, the one rule: a route is Orquester's when it proxies to the daemon's live listener, or when it sits on the port and target
//! `tailnet.json` recorded Orquester creating. Any other route is another app's: it is never changed, removed or taken over (`Taken`).
use indexmap::IndexSet;
use orq_boxes_service_1::boxes::tailscale::local::{ProxyTarget, ServeRoute, same_proxy_target};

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

fn proxies_to(route: &ServeRoute, target: &ProxyTarget) -> bool {
    route.https && route.target.as_ref().is_some_and(|own| same_proxy_target(own, target))
}

/// Whether the route still points at the target Orquester recorded creating it with.
fn at_recorded_target(route: &ServeRoute, record: &HttpsRecord) -> bool {
    matches!((&route.target, &record.target), (Some(own), Some(recorded)) if same_proxy_target(own, recorded))
}

/// The daemon's HTTPS route: one check's decision.
pub fn decide_https(input: &HttpsCheckInput<'_>) -> HttpsDecision {
    if !input.serve_known {
        return HttpsDecision::Unknown;
    }
    let HttpsCheckInput { live, record, .. } = *input;
    if let Some(live) = live {
        let serving: Vec<&ServeRoute> = input.routes.iter().filter(|route| proxies_to(route, live)).collect();
        if let Some(first) = serving.first() {
            let recorded = record.and_then(|record| serving.iter().find(|route| route.port == record.port));
            let port = recorded.unwrap_or(first).port;
            let adopt = record.is_none_or(|record| {
                !record.enabled || record.port != port || record.target.as_ref().is_none_or(|target| !same_proxy_target(target, live))
            });
            return HttpsDecision::Serving { port, adopt };
        }
    }
    let Some(record) = record.filter(|record| record.enabled) else { return HttpsDecision::Off };
    if live.is_none() {
        return HttpsDecision::HttpOff;
    }
    let Some(route) = input.routes.iter().find(|candidate| candidate.port == record.port) else {
        return HttpsDecision::Create { port: record.port, reason: HttpsCreateReason::Missing };
    };
    // Our own route, left pointing at a port nothing answers on any more (the daemon moved): repoint it.
    if at_recorded_target(route, record) && input.record_target_alive == Some(false) {
        return HttpsDecision::Create { port: record.port, reason: HttpsCreateReason::Stale };
    }
    HttpsDecision::Taken { port: record.port, by: route.target.as_ref().map(|target| target.url.clone()) }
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
    if let Some(record) = input.record {
        let route = input.routes.iter().find(|candidate| candidate.port == record.port);
        let stale = route.is_some_and(|route| at_recorded_target(route, record)) && input.record_target_alive == Some(false);
        if (route.is_none() && !input.used_ports.contains(&record.port)) || stale {
            return Some(record.port);
        }
    }
    input.candidates.iter().copied().find(|port| !input.used_ports.contains(port) && !input.preview_ports.contains(port))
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
    let own = |route: &&ServeRoute| {
        input.live.is_some_and(|live| proxies_to(route, live)) || input.record.is_some_and(|record| route.port == record.port && at_recorded_target(route, record))
    };
    input.routes.iter().filter(own).map(|route| route.port).collect()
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
    /// Nobody shares it any more (`StoredTailnetPreview::ending`).
    pub ending: bool,
}

/// Checks in a row a preview's port may be silent (a dev server restarting) before its share goes.
pub const PREVIEW_MISSES_BEFORE_REMOVAL: i64 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewDecision {
    /// Still served and listening.
    Keep,
    /// Nothing listened this time; count it.
    Miss { misses: i64 },
    /// The port stopped listening, or nobody shares it any more: remove Orquester's route and forget the share.
    Remove,
    /// The route is gone or now another app's: forget the share without touching serve config.
    Forget,
}

/// A shared preview: one check's decision.
pub fn decide_preview(input: &PreviewCheckInput<'_>) -> PreviewDecision {
    let route = input.routes.iter().find(|candidate| candidate.port == input.port);
    if !route.and_then(|route| route.target.as_ref()).is_some_and(|target| same_proxy_target(target, input.target)) {
        return PreviewDecision::Forget;
    }
    if input.ending {
        return PreviewDecision::Remove;
    }
    if input.listening {
        return PreviewDecision::Keep;
    }
    let misses = input.misses + 1;
    if misses >= PREVIEW_MISSES_BEFORE_REMOVAL { PreviewDecision::Remove } else { PreviewDecision::Miss { misses } }
}

#[cfg(test)]
#[path = "decide_test.rs"]
mod decide_test;
