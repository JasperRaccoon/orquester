//! Port of apps/daemon/src/machines/tailscale-peers.ts
//!
//! The daemon host's view of its tailnet (tailnet machines spec §4.1.1–4.1.2): `Self` and every `Peer` from Tailscale's LocalAPI
//! (`GET /localapi/v0/status` over `tailscaled.sock`), falling back to `tailscale status --json` (no shell, short timeout) when the socket is not there
//! or refuses. When neither works the read is a `tailscale-unavailable` problem that names the fix.
//!
//! Read-only: nothing here changes Tailscale state. The JSON is parsed field by field and anything unexpected is skipped, never thrown on; stderr and
//! raw bodies are never logged or returned.
use indexmap::IndexSet;
use orq_api_5::api_pkg::{MachineOs, MachineProblem, MachineProblemCode, machine_os_of_tailscale};
use rt::http::{self, HttpHeaders, RequestOptions};
use rt::intl::locale_compare;
use rt::json::{Value, get_str};
use rt::process::{ExecException, ExecFileOptions, exec_file};
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, date, re, str16};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;

/// Where `tailscaled` listens on Linux (world-writable on hosts where the daemon user may read status).
pub const TAILSCALED_SOCKET: &str = "/var/run/tailscale/tailscaled.sock";
/// The Host header the LocalAPI requires on its unix socket.
const LOCALAPI_HOST: &str = "local-tailscaled.sock";
const LOCALAPI_STATUS_PATH: &str = "/localapi/v0/status";
const READ_TIMEOUT_MS: i64 = 5_000;
/// A status body is a few KiB per peer; anything far larger is not a status.
const MAX_STATUS_BYTES: usize = 16 * 1024 * 1024;

/// One node of the tailnet as the registry uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailnetNode {
    /// Tailscale's stable node id (`ID` in the status JSON; `StableID` in some builds).
    pub stable_id: String,
    /// The OS hostname as Tailscale reports it ("jasper", "Eduard’s MacBook Pro").
    pub host_name: String,
    /// MagicDNS name without the trailing dot; `None` when the node has none.
    pub dns_name: Option<String>,
    pub os: MachineOs,
    pub online: bool,
    /// ISO time last seen; `None` when Tailscale reports the zero time (online now, or never).
    pub last_seen_at: Option<String>,
    /// IPv4 first.
    pub tailnet_ips: Vec<String>,
}

/// The tailnet as one status body tells it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailnetStatus {
    /// `Running` when connected; `Stopped`, `NeedsLogin`, … otherwise (then `self_` and `peers` are empty).
    pub backend_state: String,
    /// TS `self`. This daemon's own node; `None` when the status has none (logged out).
    pub self_: Option<TailnetNode>,
    pub peers: Vec<TailnetNode>,
}

rt::string_enum! {
    /// Which source answered a [`TailnetRead`].
    pub enum TailnetReadVia { Localapi = "localapi", Cli = "cli" }
}

/// What reading the tailnet gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TailnetRead {
    /// `ok: true`.
    Ok { status: TailnetStatus, via: TailnetReadVia },
    /// `ok: false`: the problem names the fix.
    Failed { problem: MachineProblem },
}

/// Parse a LocalAPI / `tailscale status --json` body. `None` when it is not a status at all; a stopped or logged-out backend reads as no nodes
/// (Tailscale keeps its last map, which is stale).
pub fn parse_tailnet_status(json: &str) -> Option<TailnetStatus> {
    let value = rt::json::parse(json).ok()?;
    let backend_state = get_str(&value, &["BackendState"])?.to_owned();
    if backend_state != "Running" {
        return Some(TailnetStatus { backend_state, self_: None, peers: vec![] });
    }
    let self_ = value.get("Self").and_then(node_of);
    let mut seen: IndexSet<String> = self_.iter().map(|node| node.stable_id.clone()).collect();
    let mut peers: Vec<TailnetNode> = vec![];
    for node in value.get("Peer").and_then(Value::as_object).into_iter().flat_map(|peers| peers.values()).filter_map(node_of) {
        if seen.insert(node.stable_id.clone()) {
            peers.push(node);
        }
    }
    peers.sort_by(|a, b| locale_compare(&a.host_name, &b.host_name).then_with(|| locale_compare(&a.stable_id, &b.stable_id)));
    Some(TailnetStatus { backend_state, self_, peers })
}

fn node_of(value: &Value) -> Option<TailnetNode> {
    let text = |key: &str| get_str(value, &[key]);
    let stable_id = text("StableID").or_else(|| text("ID")).unwrap_or("");
    if !re!(r"^[A-Za-z0-9._-]{1,128}$").test(stable_id) {
        return None;
    }
    let dns = str16::trim(text("DNSName").unwrap_or(""));
    let dns = dns.strip_suffix('.').unwrap_or(dns).to_lowercase();
    let host_name = text("HostName").map(str16::trim).filter(|name| !name.is_empty());
    let host_name = host_name.or_else(|| dns.split('.').next()).filter(|name| !name.is_empty())?.to_owned();
    let ips = value.get("TailscaleIPs").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
    let mut tailnet_ips: Vec<String> = ips.filter(|ip| !ip.is_empty()).map(str::to_owned).collect();
    tailnet_ips.sort_by_key(|ip| !re!(r"^\d{1,3}(\.\d{1,3}){3}$").test(ip));
    // Go's zero time (0001-01-01) is "not recorded".
    let last_seen_at = text("LastSeen").and_then(date::parse_ms).filter(|seen| *seen > 0).map(date::iso);
    Some(TailnetNode {
        stable_id: stable_id.to_owned(),
        host_name,
        dns_name: Some(dns).filter(|dns| !dns.is_empty()),
        os: machine_os_of_tailscale(text("OS")),
        online: value.get("Online") == Some(&Value::Bool(true)),
        last_seen_at,
        tailnet_ips,
    })
}

/// Reads one status body; fails when the source is not usable.
pub type StatusSource = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<String>>>;

/// The LocalAPI status over `socket_path` (default [`TAILSCALED_SOCKET`]).
pub fn local_api_status_source(socket_path: Option<&str>) -> StatusSource {
    let socket_path = socket_path.unwrap_or(TAILSCALED_SOCKET).to_owned();
    Rc::new(move || {
        let socket_path = socket_path.clone();
        Box::pin(async move { read_local_api(socket_path)?.await })
    })
}

fn read_local_api(socket_path: String) -> Result<Promise<Result<String>>> {
    let answer = Deferred::<Result<String>>::new();
    let request = http::request(RequestOptions {
        socket_path: Some(socket_path),
        path: Some(LOCALAPI_STATUS_PATH.to_owned()),
        method: Some("GET".to_owned()),
        headers: HttpHeaders::from([("Host", LOCALAPI_HOST.to_owned())]).into(),
        timeout: Some(READ_TIMEOUT_MS),
        ..Default::default()
    })?;
    let (done, req) = (answer.clone(), request.clone());
    request.on_response(move |response| {
        if response.status_code() != 200 {
            response.resume();
            done.reject(Error::new(format!("LocalAPI answered {}", response.status_code())));
            return;
        }
        let body: Rc<RefCell<Vec<u8>>> = Rc::default();
        let (chunks, req) = (body.clone(), req.clone());
        let size = Cell::new(0);
        response.on_data(move |chunk| {
            size.set(size.get() + chunk.len());
            if size.get() > MAX_STATUS_BYTES {
                req.destroy_with(Error::new("LocalAPI status too large"));
                return;
            }
            chunks.borrow_mut().extend_from_slice(chunk);
        });
        let ended = done.clone();
        response.on_end(move || {
            ended.resolve(Ok(rt::buffer::into_utf8(body.take())));
        });
        let failed = done.clone();
        response.on_error(move |error| {
            failed.reject(error.clone());
        });
    });
    let req = request.clone();
    request.on_timeout(move || req.destroy_with(Error::new("LocalAPI timed out")));
    let failed = answer.clone();
    request.on_error(move |error| {
        failed.reject(error.clone());
    });
    request.end();
    Ok(answer.promise())
}

/// `tailscale status --json` (no shell); `binary` defaults to `tailscale`.
pub fn cli_status_source(binary: Option<&str>) -> StatusSource {
    let binary = binary.unwrap_or("tailscale").to_owned();
    Rc::new(move || {
        let binary = binary.clone();
        Box::pin(async move {
            let options = ExecFileOptions { timeout: READ_TIMEOUT_MS, max_buffer: Some(MAX_STATUS_BYTES), ..Default::default() };
            match exec_file(&binary, &["status", "--json"], options).await {
                Ok(output) => Ok(output.stdout),
                // `tailscale status` exits non-zero when stopped but still prints the status JSON.
                Err(error) => match error.downcast_ref::<ExecException>().map(|failed| &failed.stdout).filter(|stdout| !stdout.is_empty()) {
                    Some(stdout) => Ok(stdout.clone()),
                    None => Err(error),
                },
            }
        })
    })
}

/// Neither source works.
pub static TAILSCALE_UNAVAILABLE_PROBLEM: LazyLock<MachineProblem> = LazyLock::new(|| MachineProblem {
    code: MachineProblemCode::TailscaleUnavailable,
    machine_id: None,
    message: "Orquester can't read this server's Tailscale status, so it can't list your tailnet machines.".to_owned(),
    fix: Some(
        "Install Tailscale on the Orquester host and run `sudo tailscale up`; if it runs already, check that `tailscale status` works for the user the Orquester daemon runs as."
            .to_owned(),
    ),
});

/// Tailscale answers but is not connected to the tailnet (stopped, logged out).
pub fn tailscale_not_running_problem(backend_state: &str) -> MachineProblem {
    let letters = re!(r"[^A-Za-z]", "g").replace(backend_state, "");
    let state = Some(str16::slice(&letters, 0, 40)).filter(|state| !state.is_empty()).unwrap_or("unknown".into());
    let fix = if state == "NeedsLogin" {
        "Run `sudo tailscale up` on the Orquester host and sign in."
    } else {
        "Run `sudo tailscale up` on the Orquester host."
    };
    MachineProblem {
        code: MachineProblemCode::TailscaleUnavailable,
        machine_id: None,
        message: format!("Tailscale on the Orquester host is not connected to your tailnet (state: {state})."),
        fix: Some(fix.to_owned()),
    }
}

/// Options of [`create_tailnet_reader`].
#[derive(Clone, Default)]
pub struct TailnetReaderOptions {
    /// Default [`local_api_status_source`].
    pub local_api: Option<StatusSource>,
    /// Default [`cli_status_source`].
    pub cli: Option<StatusSource>,
}

/// Reads the tailnet. [`create_tailnet_reader`]'s never fails; an injected one may.
pub type TailnetReader = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<TailnetRead>>>;

/// Read the tailnet: the LocalAPI first, then the CLI; never fails.
pub fn create_tailnet_reader(options: TailnetReaderOptions) -> TailnetReader {
    let sources: Rc<[(TailnetReadVia, StatusSource)]> = Rc::new([
        (TailnetReadVia::Localapi, options.local_api.unwrap_or_else(|| local_api_status_source(None))),
        (TailnetReadVia::Cli, options.cli.unwrap_or_else(|| cli_status_source(None))),
    ]);
    Rc::new(move || {
        let sources = sources.clone();
        Box::pin(async move {
            for (via, read) in sources.iter() {
                let Ok(body) = read().await else { continue };
                let Some(status) = parse_tailnet_status(&body) else { continue };
                if status.backend_state != "Running" {
                    return Ok(TailnetRead::Failed { problem: tailscale_not_running_problem(&status.backend_state) });
                }
                return Ok(TailnetRead::Ok { status, via: *via });
            }
            Ok(TailnetRead::Failed { problem: TAILSCALE_UNAVAILABLE_PROBLEM.clone() })
        })
    })
}

#[cfg(test)]
#[path = "tailscale_peers_test.rs"]
mod tailscale_peers_test;
