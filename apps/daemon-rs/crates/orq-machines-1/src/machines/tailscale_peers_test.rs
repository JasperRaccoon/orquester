//! Port of apps/daemon/src/machines/tailscale-peers.test.ts
use super::*;
use rt::testing::{fixture, temp_dir};
use serde_json::json;

fn status() -> String {
    fixture("machines/fixtures/localapi-status.json")
}
/// A source that answers `body`.
fn answers(body: impl Into<String>) -> StatusSource {
    let body = body.into();
    Rc::new(move || {
        let body = body.clone();
        Box::pin(async move { Ok(body) })
    })
}
fn refuses(message: &'static str) -> StatusSource {
    Rc::new(move || Box::pin(async move { Err(Error::new(message)) }))
}
async fn read(local_api: StatusSource, cli: StatusSource) -> TailnetRead {
    create_tailnet_reader(TailnetReaderOptions { local_api: Some(local_api), cli: Some(cli) })().await.unwrap()
}
fn read_status(read: TailnetRead) -> (TailnetStatus, TailnetReadVia) {
    match read {
        TailnetRead::Ok { status, via } => (status, via),
        TailnetRead::Failed { problem } => panic!("{problem:?}"),
    }
}
fn problem_of(read: TailnetRead) -> MachineProblem {
    match read {
        TailnetRead::Failed { problem } => problem,
        TailnetRead::Ok { status, .. } => panic!("{status:?}"),
    }
}

/// the LocalAPI status over tailscaled's socket: Self and every peer, with MagicDNS names, OS, online, last seen and IPv4 first
#[rt::test]
async fn the_local_api_status_over_tailscaleds_socket() {
    let dir = temp_dir("orq-tailnet-");
    let socket = dir.join("tailscaled.sock");
    let seen: Rc<RefCell<Vec<(String, Option<String>)>>> = Rc::default();
    let log = seen.clone();
    let server = http::create_server(move |request, response| {
        log.borrow_mut().push((request.url(), request.header("host")));
        response.write_head(200, [("content-type", "application/json")]).unwrap().end_with(status());
    });
    server.listen(socket.as_str()).await.unwrap();

    let (status, via) = read_status(read(local_api_status_source(Some(&socket)), refuses("not used")).await);
    assert_eq!(*seen.borrow(), [("/localapi/v0/status".to_owned(), Some("local-tailscaled.sock".to_owned()))]);
    assert_eq!(via, TailnetReadVia::Localapi);
    let own = status.self_.as_ref().unwrap();
    assert_eq!(own.stable_id, "nSELF0000CNTRL");
    assert_eq!(own.dns_name.as_deref(), Some("orquester-host.tail0000.ts.net"));
    let by_host = |name: &str| status.peers.iter().find(|peer| peer.host_name == name).unwrap();
    let jasper = TailnetNode {
        stable_id: "nJASPER000CNTRL".into(),
        host_name: "jasper".into(),
        dns_name: Some("jasper.tail0000.ts.net".into()),
        os: MachineOs::Linux,
        online: true,
        last_seen_at: None,
        tailnet_ips: vec!["100.64.0.2".into(), "fd7a:115c:a1e0::2".into()],
    };
    assert_eq!(*by_host("jasper"), jasper);
    let mac = by_host("Eduard’s MacBook Pro");
    assert_eq!(mac.os, MachineOs::Macos);
    assert_eq!(mac.dns_name.as_deref(), Some("eduards-macbook-pro.tail0000.ts.net"));
    let minipc = by_host("minipc-desktop-0000000");
    assert!(!minipc.online);
    assert_eq!(minipc.last_seen_at.as_deref(), Some("2026-11-21T18:30:00.000Z"));
    assert_eq!(by_host("iphone").os, MachineOs::Other);
    assert_eq!(status.peers.len(), 4);
    server.close();
}

/// no socket: tailscale status --json is read instead; neither: tailscale-unavailable with its fix; a stopped backend names `tailscale up`
#[rt::test]
async fn no_socket_reads_the_cli_and_neither_is_a_problem() {
    let no_socket = || -> StatusSource { Rc::new(|| Box::pin(async { Err(Error::new("connect ENOENT").with_code("ENOENT")) })) };
    let (via_cli, via) = read_status(read(no_socket(), answers(status())).await);
    assert_eq!(via, TailnetReadVia::Cli);
    assert_eq!(via_cli.peers.len(), 4);

    let neither = problem_of(read(no_socket(), refuses("spawn tailscale ENOENT")).await);
    assert_eq!(neither.code, MachineProblemCode::TailscaleUnavailable);
    assert!(neither.fix.unwrap().contains("tailscale up"));

    problem_of(read(answers("<html>"), refuses("no")).await);

    // A logged-out daemon's stale peer map is not read as the tailnet.
    let peers = rt::json::parse(&status()).unwrap()["Peer"].clone();
    let stopped = problem_of(read(answers(json!({ "BackendState": "NeedsLogin", "Peer": peers }).to_string()), answers(status())).await);
    assert_eq!(stopped.code, MachineProblemCode::TailscaleUnavailable);
    assert!(stopped.message.contains("NeedsLogin"));
}

// Not in the TypeScript suite: a source that goes wrong half-way must fail, or the registry's one read never ends.

async fn local_api_failure(server: http::Server) -> Error {
    let dir = temp_dir("orq-tailnet-");
    let socket = dir.join("tailscaled.sock");
    server.listen(socket.as_str()).await.unwrap();
    let failure = local_api_status_source(Some(&socket))().await.unwrap_err();
    server.close();
    failure
}

#[rt::test]
async fn a_refusing_oversized_or_cut_local_api_answer_fails() {
    let refusing = http::create_server(|_, response| response.write_head(403, ()).unwrap().end_with("no"));
    assert_eq!(local_api_failure(refusing).await.message(), "LocalAPI answered 403");

    let oversized = http::create_server(|_, response| response.write_head(200, ()).unwrap().end_with(vec![b' '; MAX_STATUS_BYTES + 1]));
    local_api_failure(oversized).await;

    let cut = http::create_server(|_, response| {
        let whole = response.clone();
        response.write_head(200, [("content-length", "100")]).unwrap().write_cb("{", move |_| whole.destroy());
    });
    local_api_failure(cut).await;
}

#[rt::test(paused)]
async fn a_silent_local_api_times_out() {
    let silent = http::create_server(|_, _| {});
    assert_eq!(local_api_failure(silent).await.message(), "LocalAPI timed out");
}

#[rt::test]
async fn a_failing_cli_still_counts_when_it_printed_the_status() {
    let dir = temp_dir("orq-tailnet-");
    let cli = |name: &str, body: &str| {
        dir.write(name, format!("#!/bin/sh\n{body}\n"));
        rt::fs::sync::chmod(&dir.join(name), 0o755).unwrap();
        cli_status_source(Some(&dir.join(name)))
    };
    assert_eq!(cli("stopped", "echo \"$*\"; exit 1")().await.unwrap(), "status --json\n");
    assert!(cli("broken", "echo broken >&2; exit 1")().await.is_err());
    assert_eq!(cli_status_source(Some(&dir.join("none")))().await.unwrap_err().code(), Some("ENOENT"));
}
