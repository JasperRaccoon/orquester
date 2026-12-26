//! Port of apps/daemon/src/devices/direct/serve.test.ts.
use super::*;
use orq_boxes_service_1::boxes::tailscale::local::{LocalTailscaleReadOptions, ServeRouteKind};

fn target(port: u16) -> ProxyTarget {
    parse_proxy_target(&format!("http://127.0.0.1:{port}")).unwrap()
}

fn web(port: u16, to: u16) -> ServeRoute {
    ServeRoute { port, kind: ServeRouteKind::Web, https: true, target: Some(target(to)) }
}

/// Tailscale running with everything on, serving `routes`.
fn snapshot(routes: Vec<ServeRoute>) -> TailscaleSnapshot {
    TailscaleSnapshot {
        installed: true,
        status_known: true,
        running: true,
        dns_name: Some("jasper.tail.ts.net".to_owned()),
        https_certs: true,
        serve_known: true,
        used_ports: routes.iter().map(|route| route.port).collect(),
        routes,
        ..Default::default()
    }
}

fn decide(snapshot: &TailscaleSnapshot, record: Option<&GateServeRecord>, record_target_alive: Option<bool>) -> GateServeDecision {
    decide_gate_serve(&GateServeInput { snapshot, live: &target(41000), record, record_target_alive })
}

fn unavailable(problem: GateUnavailableProblem) -> GateServeDecision {
    GateServeDecision::Unavailable { problem: Some(problem) }
}

/// the gate's serve route: created on the first free port, kept, repointed only when it is ours
#[test]
fn the_gates_serve_route_created_on_the_first_free_port_kept_repointed_only_when_it_is_ours() {
    let first = GateServeDecision::Create { port: GATE_SERVE_PORTS[0] };
    assert_eq!(decide(&snapshot(vec![]), None, None), first);
    // Another app on the first candidate: it is left alone, the next one is used.
    let other = snapshot(vec![web(GATE_SERVE_PORTS[0], 3000)]);
    assert_eq!(decide(&other, None, None), GateServeDecision::Create { port: GATE_SERVE_PORTS[1] });
    // Already proxying to the live gate (made before a restart): kept, and recorded.
    assert_eq!(decide(&snapshot(vec![web(10044, 41000)]), None, None), GateServeDecision::Serving { port: 10044, adopt: true });
    // Our recorded route, left on a dead port after the gate moved: repointed in place.
    let stale = GateServeRecord { port: 10044, target: target(39000) };
    let left = snapshot(vec![web(10044, 39000)]);
    assert_eq!(decide(&left, Some(&stale), Some(false)), GateServeDecision::Create { port: 10044 });
    // The recorded port now serves something that answers (someone else took it): never clobbered.
    assert_eq!(decide(&left, Some(&stale), Some(true)), first);
    // Every candidate taken: nothing changes.
    let full = snapshot(GATE_SERVE_PORTS.iter().map(|port| web(*port, 3000)).collect());
    assert_eq!(decide(&full, None, None), GateServeDecision::NoPort);
}

/// an unreadable Tailscale status or missing MagicDNS name doesn't diagnose a stopped backend
#[rt::test]
async fn an_unreadable_tailscale_status_or_missing_magic_dns_name_doesnt_diagnose_a_stopped_backend() {
    let decision = async |stdout: &'static str| {
        let run: CommandRunner = Rc::new(move |_, _, _| Box::pin(async move { Ok(RunResult { stdout: stdout.to_owned(), stderr: String::new() }) }));
        let daemon = Rc::new(|| DaemonHttpAddress { host: "127.0.0.1".to_owned(), port: 41000 });
        let cli = create_local_tailscale(LocalTailscaleDeps { run: Some(run), ..LocalTailscaleDeps::new(daemon) });
        decide(&cli.snapshot(LocalTailscaleReadOptions::default()).await, None, None)
    };
    assert_eq!(decision("The Tailscale GUI failed to start").await, unavailable(GateUnavailableProblem::StatusUnreadable));
    assert_eq!(decision(r#"{"BackendState":"Running","Self":{}}"#).await, unavailable(GateUnavailableProblem::MissingDns));
}

/// the gate's serve route needs Tailscale running with HTTPS certificates; only ours is ever removed
#[test]
fn the_gates_serve_route_needs_tailscale_running_with_https_certificates_only_ours_is_ever_removed() {
    let up = snapshot(vec![]);
    let missing = TailscaleSnapshot { installed: false, ..up.clone() };
    assert_eq!(decide(&missing, None, None), GateServeDecision::Unavailable { problem: None });
    let down = TailscaleSnapshot { running: false, ..up.clone() };
    assert_eq!(decide(&down, None, None), unavailable(GateUnavailableProblem::TailscaleUnavailable));
    let no_certs = TailscaleSnapshot { https_certs: false, ..up };
    assert_eq!(decide(&no_certs, None, None), unavailable(GateUnavailableProblem::TailscaleHttpsDisabled));

    let routes = [web(10043, 3000), web(10044, 41000), web(10045, 39000)];
    let record = GateServeRecord { port: 10045, target: target(39000) };
    let input = OwnGateServePortsInput { live: Some(&target(41000)), record: Some(&record), routes: &routes };
    assert_eq!(own_gate_serve_ports(&input), [10044, 10045]);
}
