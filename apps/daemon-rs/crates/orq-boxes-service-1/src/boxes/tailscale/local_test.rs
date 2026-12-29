//! Port of apps/daemon/src/boxes/tailscale/local.test.ts
use super::*;
use rt::process::ExecException;
use serde_json::json;

const NAME: &str = "ryzen7700.taila64f1b.ts.net";

// Shapes as `tailscale status --json` / `tailscale serve status --json` (1.102) print them, trimmed.
fn status_running() -> String {
    json!({
        "BackendState": "Running",
        "TailscaleIPs": ["100.80.44.62", "fd7a:115c:a1e0::8835:2c3f"],
        "Self": { "DNSName": "ryzen7700.taila64f1b.ts.net.", "HostName": "ryzen7700", "TailscaleIPs": ["fd7a:115c:a1e0::8835:2c3f", "100.80.44.62"] },
        "MagicDNSSuffix": "taila64f1b.ts.net",
        "CertDomains": ["ryzen7700.taila64f1b.ts.net"]
    })
    .to_string()
}
fn status_stopped() -> String {
    json!({ "BackendState": "Stopped", "Self": { "DNSName": "ryzen7700.taila64f1b.ts.net.", "TailscaleIPs": [] } }).to_string()
}
fn serves(host_port: String, proxy: &str) -> String {
    json!({ "TCP": { "10000": { "HTTPS": true } }, "Web": { host_port: { "Handlers": { "/": { "Proxy": proxy } } } } }).to_string()
}
fn serve_daemon() -> String {
    serves(format!("{NAME}:10000"), "http://127.0.0.1:47831")
}
fn serve_other() -> String {
    serves(format!("{NAME}:10000"), "http://127.0.0.1:3000")
}
fn address(host: &str, port: u16) -> DaemonHttpAddress {
    DaemonHttpAddress { host: host.into(), port }
}
fn daemon() -> DaemonHttpAddress {
    address("127.0.0.1", 47831)
}

/// Every command line run, answered by a function.
#[derive(Clone)]
struct FakeRunner {
    calls: Rc<RefCell<Vec<String>>>,
    answer: Rc<dyn Fn(&str) -> Result<RunResult>>,
}
impl FakeRunner {
    fn new(answer: impl Fn(&str) -> Result<RunResult> + 'static) -> Self {
        Self { calls: Rc::default(), answer: Rc::new(answer) }
    }
    fn run(&self) -> CommandRunner {
        let this = self.clone();
        Rc::new(move |file, args, _| {
            let line = [vec![file], args].concat().join(" ");
            this.calls.borrow_mut().push(line.clone());
            let answer = (this.answer)(&line);
            Box::pin(async move { answer })
        })
    }
    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
}

fn ok(stdout: impl Into<String>) -> Result<RunResult> {
    Ok(RunResult { stdout: stdout.into(), stderr: String::new() })
}
fn refused(stderr: &str) -> Result<RunResult> {
    let message = format!("Command failed: tailscale\n{stderr}");
    Err(ExecException { exit_code: Some(1), stderr: stderr.into(), ..ExecException::new(message) }.into())
}

fn deps(runner: &FakeRunner) -> LocalTailscaleDeps {
    LocalTailscaleDeps { run: Some(runner.run()), ..LocalTailscaleDeps::new(Rc::new(daemon)) }
}
/// As user `orquester`, not root.
fn deps_as_orquester(runner: &FakeRunner) -> LocalTailscaleDeps {
    LocalTailscaleDeps { user: Some(Rc::new(|| "orquester".into())), is_root: Some(Rc::new(|| false)), ..deps(runner) }
}
const CACHED: LocalTailscaleReadOptions = LocalTailscaleReadOptions { fresh: false };

/// parseTailscaleStatus: state, DNS name without the trailing dot, first IPv4
#[test]
fn parse_status_state_name_and_first_ipv4() {
    let parsed = |running, dns_name: Option<&str>, tailnet_ip: Option<&str>, https_certs| {
        Some(ParsedStatus { running, dns_name: dns_name.map(Into::into), tailnet_ip: tailnet_ip.map(Into::into), https_certs })
    };
    assert_eq!(parse_tailscale_status(&status_running()), parsed(true, Some(NAME), Some("100.80.44.62"), true));
    assert_eq!(parse_tailscale_status(&status_stopped()), parsed(false, Some(NAME), None, false));
    let unnamed = json!({ "BackendState": "Running", "Self": { "DNSName": "" } }).to_string();
    assert_eq!(parse_tailscale_status(&unnamed), parsed(true, None, None, false));
    assert_eq!(parse_tailscale_status("not json"), None);
}

/// parseServeRoutes: each port's kind and proxy target, files and paths without one
#[test]
fn parse_serve_routes_kinds_and_targets() {
    let json = json!({
        "TCP": {
            "443": { "HTTPS": true },
            "5173": { "HTTPS": true },
            "8443": { "TCPForward": "127.0.0.1:9000", "TerminateTLS": NAME },
            "2222": { "TCPForward": "localhost:22" }
        },
        "Web": {
            format!("{NAME}:443"): { "Handlers": { "/": { "Path": "/srv/www" } } },
            format!("{NAME}:5173"): { "Handlers": { "/": { "Proxy": "http://[::1]:5173" } } }
        }
    })
    .to_string();
    let route = |port, kind, https, target: Option<(&str, u16, &str)>| ServeRoute {
        port,
        kind,
        https,
        target: target.map(|(host, port, url)| ProxyTarget { host: host.into(), port, url: url.into() }),
    };
    assert_eq!(
        parse_serve_routes(&json, Some(NAME)).routes,
        [
            route(443, ServeRouteKind::Web, true, None),
            route(2222, ServeRouteKind::Tcp, false, Some(("localhost", 22, "http://localhost:22"))),
            route(5173, ServeRouteKind::Web, true, Some(("::1", 5173, "http://[::1]:5173"))),
            route(8443, ServeRouteKind::Tcp, true, Some(("127.0.0.1", 9000, "http://127.0.0.1:9000"))),
        ]
    );
}

/// serveTarget: loopback for loopback and wildcard binds, else the bound host
#[test]
fn serve_target_loopback_or_the_bound_host() {
    assert_eq!(serve_target(&daemon()), "http://127.0.0.1:47831");
    assert_eq!(serve_target(&address("0.0.0.0", 9000)), "http://127.0.0.1:9000");
    assert_eq!(serve_target(&address("192.168.1.5", 9000)), "http://192.168.1.5:9000");
    assert_eq!(serve_target(&address("fd00::5", 9000)), "http://[fd00::5]:9000");
}

/// state: not installed
#[rt::test]
async fn state_not_installed() {
    let runner = FakeRunner::new(|_| Err(Error::new("spawn tailscale ENOENT").with_code("ENOENT")));
    let state = create_local_tailscale(deps(&runner)).state(CACHED).await;
    assert!(!state.installed);
    assert!(!state.running);
    assert_eq!(state.serve_command, None);
    assert_eq!(state.suggested_url, None);
}

/// state: installed but stopped, or tailscaled down
#[rt::test]
async fn state_stopped_or_down() {
    let state = create_local_tailscale(deps(&FakeRunner::new(|_| ok(status_stopped())))).state(CACHED).await;
    assert!(state.installed);
    assert!(!state.running);
    assert!(!state.serving);
    assert_eq!(state.serve_command.as_deref(), Some("tailscale serve --bg --https=10000 http://127.0.0.1:47831"));

    let runner = FakeRunner::new(|_| refused("failed to connect to local tailscaled; it doesn't appear to be running"));
    let down = create_local_tailscale(deps(&runner));
    assert_eq!((down.state(CACHED).await.installed, down.state(CACHED).await.running), (true, false));
}

/// an unreadable serve response isn't an empty set of routes available to overwrite
#[rt::test]
async fn an_unreadable_serve_response_is_not_known() {
    let runner = FakeRunner::new(|line| ok(if line == "tailscale status --json" { status_running() } else { "The Tailscale GUI failed to start".into() }));
    let local = create_local_tailscale(deps(&runner));
    assert!(!local.snapshot(CACHED).await.serve_known);
    let state = local.state(CACHED).await;
    assert_eq!((state.running, state.serving, state.suggested_url, state.serve_command), (true, false, None, None));
}

/// state: a port serves the daemon by any proxy form or a TLS-terminated forward, never on another machine's name or an address the
/// daemon isn't bound to
#[rt::test]
async fn state_finds_the_daemons_port() {
    async fn state_of(serve: String, daemon: DaemonHttpAddress) -> BoxLocalTailscale {
        let runner = FakeRunner::new(move |line| ok(if line == "tailscale status --json" { status_running() } else { serve.clone() }));
        let deps = LocalTailscaleDeps { run: Some(runner.run()), ..LocalTailscaleDeps::new(Rc::new(move || daemon.clone())) };
        create_local_tailscale(deps).state(CACHED).await
    }
    let web = |host_port: String, proxy: &str| json!({ "Web": { host_port: { "Handlers": { "/": { "Proxy": proxy } } } } }).to_string();
    let short = state_of(web(format!("{NAME}:443"), "localhost:47831"), daemon()).await;
    assert_eq!((short.serving, short.serve_port, short.suggested_url), (true, 443, Some(format!("https://{NAME}"))));
    let forward = json!({ "TCP": { "8443": { "TCPForward": "127.0.0.1:47831", "TerminateTLS": NAME } } }).to_string();
    let tcp = state_of(forward, daemon()).await;
    assert_eq!((tcp.serving, tcp.serve_port), (true, 8443));
    assert!(!state_of(web("other.taila64f1b.ts.net:443".into(), "http://127.0.0.1:47831"), daemon()).await.serving);
    // A daemon bound to its LAN address is not reached through loopback.
    assert!(!state_of(serve_daemon(), address("192.168.1.5", 47831)).await.serving);
    let nothing = state_of("{}".into(), daemon()).await;
    assert_eq!((nothing.serving, nothing.serve_port), (false, 10000));
}

/// state: a read begun before a serve change is neither joined nor cached after it
#[rt::test]
async fn a_read_begun_before_a_change_is_dropped() {
    let serving = Rc::new(Cell::new(false));
    let served = serving.clone();
    let runner = FakeRunner::new(move |line| match line {
        "tailscale status --json" => ok(status_running()),
        "tailscale serve status --json" => ok(if served.get() { serve_daemon() } else { "{}".into() }),
        _ => {
            served.set(served.get() || line.starts_with("tailscale serve --bg"));
            ok("{}")
        }
    });
    let (at_prefs, release) = (Deferred::new(), Deferred::new());
    let (reached, released, first, answer) = (at_prefs.clone(), release.promise(), Cell::new(true), runner.run());
    let run: CommandRunner = Rc::new(move |file, args, options| {
        let waits = (args.contains(&"prefs".to_owned()) && first.replace(false)).then(|| released.clone());
        if waits.is_some() {
            reached.resolve(());
        }
        let answer = answer(file, args, options);
        Box::pin(async move {
            if let Some(released) = waits {
                released.await;
            }
            answer.await
        })
    });
    let local = create_local_tailscale(LocalTailscaleDeps { run: Some(run), ..deps_as_orquester(&runner) });
    let reader = local.clone();
    let before = rt::spawn(async move { reader.state(CACHED).await });
    at_prefs.promise().await;
    assert!(local.serve(10000).await.is_ok());
    assert!(local.state(LocalTailscaleReadOptions { fresh: true }).await.serving);
    release.resolve(());
    assert!(!before.await.serving);
    assert!(local.cached().unwrap().serving);
}

/// state: serving the daemon, cached until fresh is asked
#[rt::test]
async fn state_serving_is_cached_until_fresh() {
    let now = Rc::new(Cell::new(0));
    let runner = FakeRunner::new(|line| match line {
        "tailscale status --json" => ok(status_running()),
        "tailscale debug prefs" => ok(json!({ "OperatorUser": "orquester", "WantRunning": true }).to_string()),
        _ => ok(serve_daemon()),
    });
    let clock = now.clone();
    let local = create_local_tailscale(LocalTailscaleDeps { now: Some(Rc::new(move || clock.get())), ..deps_as_orquester(&runner) });
    assert_eq!(local.cached(), None);
    let state = local.state(CACHED).await;
    assert_eq!(
        state,
        BoxLocalTailscale {
            installed: true,
            running: true,
            dns_name: Some(NAME.into()),
            tailnet_ip: Some("100.80.44.62".into()),
            serve_port: 10000,
            serving: true,
            suggested_url: Some(format!("https://{NAME}:10000")),
            serve_command: Some("tailscale serve --bg --https=10000 http://127.0.0.1:47831".into()),
            operator_ok: Some(true),
        }
    );
    assert_eq!(local.cached(), Some(state));
    now.set(1_000);
    local.state(CACHED).await;
    assert_eq!(runner.calls().len(), 3);
    local.state(LocalTailscaleReadOptions { fresh: true }).await;
    assert_eq!(runner.calls().len(), 6);
}

/// state: port 10000 serving another target is left alone; the next free port is suggested
#[rt::test]
async fn state_suggests_the_next_free_port() {
    let runner = FakeRunner::new(|line| ok(if line == "tailscale status --json" { status_running() } else { serve_other() }));
    let state = create_local_tailscale(deps(&runner)).state(CACHED).await;
    assert!(!state.serving);
    assert_eq!(state.serve_port, 10001);
    assert_eq!(state.suggested_url, Some(format!("https://{NAME}:10001")));
    assert_eq!(state.serve_command.as_deref(), Some("tailscale serve --bg --https=10001 http://127.0.0.1:47831"));
}

/// serve: runs tailscale serve without sudo when allowed
#[rt::test]
async fn serve_without_sudo_when_allowed() {
    let runner = FakeRunner::new(|_| ok(""));
    let result = create_local_tailscale(deps(&runner)).serve(10000).await;
    assert_eq!(result, Ok(Served { port: 10000, sudo: false }));
    assert_eq!(runner.calls(), ["tailscale serve --bg --https=10000 http://127.0.0.1:47831"]);
}

/// Refuses `tailscale serve …` itself and allows everything else.
fn refuses_the_user() -> FakeRunner {
    FakeRunner::new(|line| if line.starts_with("tailscale serve") { refused("Access denied: serve config denied") } else { ok("") })
}

/// serve: a permission refusal retries once through passwordless sudo
#[rt::test]
async fn serve_retries_through_passwordless_sudo() {
    let runner = refuses_the_user();
    let result = create_local_tailscale(deps(&runner)).serve(10000).await;
    assert_eq!(result, Ok(Served { port: 10000, sudo: true }));
    assert_eq!(
        runner.calls(),
        [
            "tailscale serve --bg --https=10000 http://127.0.0.1:47831",
            "sudo -n true",
            "sudo -n tailscale serve --bg --https=10000 http://127.0.0.1:47831"
        ]
    );
}

/// serve: without sudo, the permission refusal names both remedies
#[rt::test]
async fn serve_refusal_names_both_remedies() {
    let runner = FakeRunner::new(|line| {
        if line.starts_with("sudo") {
            refused("sudo: a password is required")
        } else {
            refused("Access denied: serve config denied. Use 'sudo tailscale set --operator=$USER'")
        }
    });
    let local = create_local_tailscale(LocalTailscaleDeps { user: Some(Rc::new(|| "orquester".into())), ..deps(&runner) });
    let refusal = local.serve(10000).await.unwrap_err();
    assert_eq!(refusal.reason, ChangeRefusalReason::Permission);
    let remedies = ["sudo tailscale set --operator=orquester", "sudo tailscale serve --bg --https=10000 http://127.0.0.1:47831"];
    assert_eq!(refusal.commands, remedies);
    for remedy in remedies {
        assert!(refusal.message.contains(remedy), "{}", refusal.message);
    }
    assert_eq!(runner.calls(), ["tailscale serve --bg --https=10000 http://127.0.0.1:47831", "sudo -n true"]);
}

/// serve: another failure is reported with Tailscale's line and link
#[rt::test]
async fn serve_failure_has_tailscales_line_and_link() {
    let runner =
        FakeRunner::new(|_| refused("Serve is not enabled on your tailnet.\nTo enable, visit:\n\n         https://login.tailscale.com/f/serve?node=abc\n"));
    let result = create_local_tailscale(deps(&runner)).serve(10000).await;
    let message = "Serve is not enabled on your tailnet. https://login.tailscale.com/f/serve?node=abc".to_owned();
    assert_eq!(result, Err(ServeRefusal { reason: ChangeRefusalReason::Failed, message, commands: vec![] }));
    assert_eq!(runner.calls().len(), 1);
}

/// a command killed by its timeout is reported as Tailscale not answering
#[rt::test]
async fn a_timed_out_command_says_so() {
    let runner = FakeRunner::new(|line| {
        let base = ExecException::new(format!("Command failed: {line}\n"));
        Err(ExecException { killed: true, signal: Some(rt::process::SIGTERM), ..base }.into())
    });
    let local = create_local_tailscale(deps_as_orquester(&runner));
    let message = "tailscale serve failed: Tailscale did not answer in time".to_owned();
    assert_eq!(local.serve(10000).await, Err(ServeRefusal { reason: ChangeRefusalReason::Failed, message, commands: vec![] }));
    let refusal = local.set_operator().await.unwrap_err();
    let message = "tailscale set --operator failed: Tailscale did not answer in time";
    assert_eq!((refusal.reason, refusal.message.as_str()), (ChangeRefusalReason::Failed, message));
}

/// state: operatorOk follows Tailscale's OperatorUser, and is absent when it can't be told
#[rt::test]
async fn operator_ok_follows_tailscales_operator_user() {
    let runner = |prefs: fn() -> Result<RunResult>| {
        FakeRunner::new(move |line| match line {
            "tailscale status --json" => ok(status_running()),
            "tailscale debug prefs" => prefs(),
            _ => ok(serve_daemon()),
        })
    };
    let other = runner(|| ok(json!({ "OperatorUser": "jasper" }).to_string()));
    assert_eq!(create_local_tailscale(deps_as_orquester(&other)).state(CACHED).await.operator_ok, Some(false));
    let unknown = runner(|| refused("unknown subcommand"));
    let state = create_local_tailscale(deps_as_orquester(&unknown)).state(CACHED).await;
    assert!(json::to_value(&state).get("operatorOk").is_none());
    let root = runner(|| refused("unused"));
    let local = create_local_tailscale(LocalTailscaleDeps { is_root: Some(Rc::new(|| true)), ..deps(&root) });
    assert_eq!(local.state(CACHED).await.operator_ok, Some(true));
    assert!(!root.calls().contains(&"tailscale debug prefs".to_owned()));
}

/// setOperator: sudo -n tailscale set --operator=<user>; without passwordless sudo it names the command
#[rt::test]
async fn set_operator_through_sudo_or_names_the_command() {
    let allowed = FakeRunner::new(|_| ok(""));
    assert_eq!(create_local_tailscale(deps_as_orquester(&allowed)).set_operator().await, Ok(Changed { sudo: true }));
    assert_eq!(allowed.calls(), ["sudo -n tailscale set --operator=orquester"]);

    let runner = FakeRunner::new(|_| refused("sudo: a password is required"));
    let refusal = create_local_tailscale(deps_as_orquester(&runner)).set_operator().await.unwrap_err();
    assert_eq!(refusal.reason, ChangeRefusalReason::Permission);
    assert_eq!(refusal.command, "sudo tailscale set --operator=orquester");
}

/// setOperator: another failure is reported with the command's own line
#[rt::test]
async fn set_operator_reports_another_failure() {
    for stderr in ["failed to connect to local tailscaled; it doesn't appear to be running", "sudo: tailscale: command not found"] {
        let runner = FakeRunner::new(move |line| {
            let base = ExecException::new(format!("Command failed: {line}\n{stderr}"));
            Err(ExecException { exit_code: Some(1), stderr: stderr.into(), ..base }.into())
        });
        let refusal = create_local_tailscale(deps_as_orquester(&runner)).set_operator().await.unwrap_err();
        let command = "sudo tailscale set --operator=orquester".to_owned();
        assert_eq!(refusal, ChangeRefusal { reason: ChangeRefusalReason::Failed, message: stderr.into(), command });
    }
}

/// setOperator: sudo's warning about this machine's name does not hide the command's error
#[rt::test]
async fn set_operator_skips_sudos_host_warning() {
    let warning = "sudo: unable to resolve host box-1: Name or service not known";
    let real = "failed to connect to local tailscaled";
    for (stderr, message) in [(format!("{warning}\n{real}"), real), (warning.to_owned(), warning)] {
        let runner = FakeRunner::new(move |line| {
            let base = ExecException::new(format!("Command failed: {line}\n{stderr}"));
            Err(ExecException { exit_code: Some(1), stderr: stderr.clone(), ..base }.into())
        });
        let refusal = create_local_tailscale(deps_as_orquester(&runner)).set_operator().await.unwrap_err();
        assert_eq!(refusal.message, message);
    }
}

/// unserve: removes one port's handler, through sudo -n when Tailscale refuses the user
#[rt::test]
async fn unserve_through_sudo_when_refused() {
    let runner = refuses_the_user();
    assert_eq!(create_local_tailscale(deps(&runner)).unserve(5173).await, Ok(Changed { sudo: true }));
    assert_eq!(runner.calls(), ["tailscale serve --https=5173 off", "sudo -n true", "sudo -n tailscale serve --https=5173 off"]);
}
