//! Port of apps/daemon/src/tailnet/decide.test.ts.
use super::*;
use orq_boxes_service_1::boxes::tailscale::local::{ServeRouteKind, parse_proxy_target};

const LIVE: &str = "http://127.0.0.1:47831";
const OLD: &str = "http://127.0.0.1:47000";
const OTHER: &str = "http://127.0.0.1:3000";

fn target(text: &str) -> ProxyTarget {
    parse_proxy_target(text).unwrap()
}

fn web(port: u16, proxy: Option<&str>) -> ServeRoute {
    ServeRoute { port, kind: ServeRouteKind::Web, https: true, target: proxy.map(target) }
}

fn record(port: u16, at: Option<&str>, enabled: bool) -> HttpsRecord {
    HttpsRecord { enabled, port, target: at.map(target) }
}

/// decideHttps: state in, action out
#[test]
fn decide_https_state_in_action_out() {
    let live = target(LIVE);
    struct Case {
        label: &'static str,
        serve_known: bool,
        live: bool,
        record: Option<HttpsRecord>,
        routes: Vec<ServeRoute>,
        alive: Option<bool>,
        expected: HttpsDecision,
    }
    let case = |label, record, routes, alive, expected| Case { label, serve_known: true, live: true, record, routes, alive, expected };
    let ours = || Some(record(10000, Some(LIVE), true));
    let moved = || Some(record(10000, Some(OLD), true));
    let cases = [
        Case { serve_known: false, ..case("serve status unreadable: change nothing", ours(), vec![], None, HttpsDecision::Unknown) },
        case("never set up, nothing serving", None, vec![], None, HttpsDecision::Off),
        case("turned off, nothing serving", Some(record(10000, None, false)), vec![], None, HttpsDecision::Off),
        case("serving the live daemon as recorded", ours(), vec![web(10000, Some(LIVE))], None, HttpsDecision::Serving { port: 10000, adopt: false }),
        case(
            "a route to the daemon made elsewhere is adopted",
            None,
            vec![web(10000, Some("localhost:47831"))],
            None,
            HttpsDecision::Serving { port: 10000, adopt: true },
        ),
        case("the route was deleted: recreate it", ours(), vec![], None, HttpsDecision::Create { port: 10000, reason: HttpsCreateReason::Missing }),
        case(
            "our route still points at the old port, which is dead: repoint it",
            moved(),
            vec![web(10000, Some(OLD))],
            Some(false),
            HttpsDecision::Create { port: 10000, reason: HttpsCreateReason::Stale },
        ),
        case(
            "our old target answers again (another app took the port): leave it",
            moved(),
            vec![web(10000, Some(OLD))],
            Some(true),
            HttpsDecision::Taken { port: 10000, by: Some(OLD.to_owned()) },
        ),
        case(
            "another app serves the port now: never taken over",
            ours(),
            vec![web(10000, Some(OTHER))],
            Some(false),
            HttpsDecision::Taken { port: 10000, by: Some(OTHER.to_owned()) },
        ),
        case("a file server on the port", ours(), vec![web(10000, None)], None, HttpsDecision::Taken { port: 10000, by: None }),
        Case { live: false, ..case("wanted while the HTTP transport is off", ours(), vec![], None, HttpsDecision::HttpOff) },
    ];
    for case in &cases {
        let input = HttpsCheckInput {
            serve_known: case.serve_known,
            live: case.live.then_some(&live),
            record: case.record.as_ref(),
            routes: &case.routes,
            record_target_alive: case.alive,
        };
        assert_eq!(decide_https(&input), case.expected, "{}", case.label);
    }
}

/// chooseHttpsPort: the recorded port when free or our stale route, else the first unused candidate
#[test]
fn choose_https_port_the_recorded_port_when_free_or_our_stale_route_else_the_first_unused_candidate() {
    let candidates = [10000, 10001, 10002];
    let none = IndexSet::new();
    let base = ChooseHttpsPortInput { record: None, routes: &[], used_ports: &[], candidates: &candidates, preview_ports: &none, record_target_alive: None };
    assert_eq!(choose_https_port(&base), Some(10000));
    assert_eq!(choose_https_port(&ChooseHttpsPortInput { used_ports: &[10000], routes: &[web(10000, Some(OTHER))], ..base }), Some(10001));
    assert_eq!(choose_https_port(&ChooseHttpsPortInput { preview_ports: &IndexSet::from([10000]), ..base }), Some(10001));
    assert_eq!(choose_https_port(&ChooseHttpsPortInput { record: Some(&record(10002, Some(LIVE), true)), ..base }), Some(10002));
    let stale = ChooseHttpsPortInput {
        record: Some(&record(10002, Some(OLD), true)),
        routes: &[web(10002, Some(OLD))],
        used_ports: &[10002],
        record_target_alive: Some(false),
        ..base
    };
    assert_eq!(choose_https_port(&stale), Some(10002));
    assert_eq!(choose_https_port(&ChooseHttpsPortInput { used_ports: &candidates, ..base }), None);
}

/// ownHttpsRoutes: only routes to the live daemon or our recorded one
#[test]
fn own_https_routes_only_routes_to_the_live_daemon_or_our_recorded_one() {
    let routes = [web(10000, Some(LIVE)), web(10001, Some(OTHER)), web(10002, Some(OLD))];
    let own = |live: Option<&str>, record: Option<HttpsRecord>| {
        own_https_routes(&OwnHttpsRoutesInput { live: live.map(target).as_ref(), record: record.as_ref(), routes: &routes })
    };
    assert_eq!(own(Some(LIVE), None), [10000]);
    assert_eq!(own(Some(LIVE), Some(record(10002, Some(OLD), true))), [10000, 10002]);
    assert!(own(None, Some(record(10001, Some(OLD), true))).is_empty());
}

/// decidePreview: kept while listening, removed after two silent checks or once nobody shares it, forgotten when no longer ours
#[test]
fn decide_preview_kept_while_listening_removed_after_two_silent_checks_or_once_nobody_shares_it_forgotten_when_no_longer_ours() {
    let shared = "http://127.0.0.1:5173";
    let check = |routes: &[ServeRoute], listening: bool, misses: i64, ending: bool| {
        decide_preview(&PreviewCheckInput { port: 5173, target: &target(shared), routes, listening, misses, ending })
    };
    let decide = |routes: &[ServeRoute], listening: bool, misses: i64| check(routes, listening, misses, false);
    let routes = [web(5173, Some(shared))];
    assert_eq!(decide(&routes, true, 1), PreviewDecision::Keep);
    assert_eq!(decide(&routes, false, 0), PreviewDecision::Miss { misses: 1 });
    assert_eq!(decide(&routes, false, 1), PreviewDecision::Remove);
    assert_eq!(check(&routes, true, 0, true), PreviewDecision::Remove);
    assert_eq!(check(&[], true, 0, true), PreviewDecision::Forget);
    assert_eq!(decide(&[], true, 0), PreviewDecision::Forget);
    assert_eq!(decide(&[web(5173, Some("http://127.0.0.1:9999"))], true, 0), PreviewDecision::Forget);
}
