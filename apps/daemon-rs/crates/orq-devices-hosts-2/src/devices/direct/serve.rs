//! Port of apps/daemon/src/devices/direct/serve.ts: `tailscale serve` on the owner's device machine (tailnet machines spec §4.5 item
//! 1), the stream gate's loopback port behind the machine's own MagicDNS HTTPS name, so an HTTPS Orquester page can stream from it (a
//! valid certificate, no mixed-content block). Everything runs ON the machine through its box link, with the same CLI handling as the
//! daemon's own serve route (`boxes/tailscale/local.rs`: no shell, short timeouts, `sudo -n` only when Tailscale refuses the user,
//! never a password prompt) and the same ownership rules (`tailnet/decide.rs`: a route is ours when it proxies to the live gate or
//! sits on the port and target we recorded; any other app's route is never changed, removed or taken over).
//!
//! The CLI: `tailscale` on the PATH (Linux, Homebrew), or inside the App Store app on macOS
//! (`/Applications/Tailscale.app/Contents/MacOS/Tailscale`). Its record (`serve.json` beside the gate) holds the port and target
//! Orquester created.
use crate::tailnet::decide::{
    ChooseHttpsPortInput, HttpsCheckInput, HttpsDecision, HttpsRecord, OwnHttpsRoutesInput, choose_https_port, decide_https, own_https_routes,
};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{BoxOs, MachineProblem, MachineProblemCode};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxExecOptions};
use orq_boxes_service_1::boxes::tailscale::local::{
    CommandRunner, DaemonHttpAddress, LocalTailscale, LocalTailscaleDeps, ProxyTarget, RunResult, ServeRoute, TailscaleSnapshot,
    create_local_tailscale, parse_proxy_target,
};
use orq_devices_hosts_1::devices::hosts::r#box::remote::{ExecRemoteOptions, exec_remote};
use rt::path::posix;
use rt::{Env, Error, json, num, str16};
use serde_json::json;
use std::rc::Rc;

/// HTTPS ports tried, in order, for a machine's direct stream (apart from the daemon's own 10000–10005).
pub const GATE_SERVE_PORTS: &[u16] = &[10043, 10044, 10045, 10046, 10047, 8444];

/// Where the CLI is and who runs it, from [`TAILSCALE_LOCATE_SCRIPT`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MachineTailscaleCli {
    /// The CLI's path; `None` when Tailscale is not installed.
    pub cli: Option<String>,
    pub user: Option<String>,
    pub uid: Option<i64>,
}

/// Prints `cli=`, `user=`, `uid=` (constants only; the PATH comes from the env).
pub const TAILSCALE_LOCATE_SCRIPT: &str = r#"for c in "$(command -v tailscale 2>/dev/null)" /Applications/Tailscale.app/Contents/MacOS/Tailscale /opt/homebrew/bin/tailscale /usr/local/bin/tailscale /usr/bin/tailscale; do
  if [ -n "$c" ] && [ -x "$c" ]; then printf 'cli=%s\n' "$c"; break; fi
done
printf 'user=%s\n' "$(id -un 2>/dev/null)"
printf 'uid=%s\n' "$(id -u 2>/dev/null)"
"#;

/// Reads [`TAILSCALE_LOCATE_SCRIPT`]'s output.
pub fn parse_tailscale_locate(stdout: &str) -> MachineTailscaleCli {
    let mut values: IndexMap<&str, &str> = IndexMap::new();
    for line in rt::re!(r"\r?\n").split(stdout) {
        if let Some((key, value)) = line.split_once('=').filter(|(key, _)| !key.is_empty()) {
            values.insert(key, str16::trim(value));
        }
    }
    let text = |key: &str| values.get(key).copied().filter(|value| !value.is_empty());
    MachineTailscaleCli {
        cli: text("cli").map(str::to_owned),
        user: text("user").map(str::to_owned),
        uid: text("uid").map(num::number).filter(|uid| num::is_integer(*uid)).map(|uid| uid as i64),
    }
}

const RUN_TIMEOUT_MS: i64 = 35_000;

/// The [`CommandRunner`] `create_local_tailscale` expects, run on the machine: `tailscale` (also after `sudo -n`) is the located CLI;
/// a non-zero exit fails with its output (`stdout`/`stderr` props), a missing CLI with `ENOENT`.
pub fn remote_tailscale_runner(link: Rc<dyn BoxConnection>, located: MachineTailscaleCli, env: Env) -> CommandRunner {
    // The macOS app (also reachable through a PATH symlink) can try to open its GUI from a background job and exit 0 with an error on
    // stdout. Force CLI mode for reads and changes.
    let mut cli_env = env;
    if link.sys().os == BoxOs::Darwin {
        cli_env.insert("TAILSCALE_BE_CLI".to_owned(), "1".to_owned());
    }
    Rc::new(move |file, args, options| {
        let (link, cli, env) = (link.clone(), located.cli.clone(), cli_env.clone());
        Box::pin(async move {
            let names_cli = |index: usize| args[index] == "tailscale" && index > 0 && args[index - 1] == "-n";
            let argv = if file == "sudo" {
                (0..args.len()).map(|index| cli.clone().filter(|_| names_cli(index)).unwrap_or_else(|| args[index].clone())).collect()
            } else {
                args.clone()
            };
            let uninstalled = file == "sudo" && cli.is_none() && args.iter().any(|arg| arg == "tailscale");
            let command = if file == "tailscale" { cli } else { Some(file) };
            let Some(command) = command.filter(|_| !uninstalled) else {
                return Err(Error::new("tailscale is not installed").with_code("ENOENT").with_prop("stdout", "").with_prop("stderr", ""));
            };
            let name = posix::basename(&command);
            let spec = BoxExecOptions { command, args: argv, env: Some(env), ..Default::default() };
            let limits = ExecRemoteOptions { timeout_ms: Some(options.timeout_ms.min(RUN_TIMEOUT_MS)), ..Default::default() };
            let result = exec_remote(&*link, spec, limits).await?;
            if result.exit_code != 0 {
                let message = [str16::trim(&result.stderr), str16::trim(&result.stdout)].into_iter().find(|text| !text.is_empty()).map(str::to_owned);
                let error = Error::new(message.unwrap_or_else(|| format!("{name} exited {}", result.exit_code)))
                    .with_prop("stdout", result.stdout)
                    .with_prop("stderr", result.stderr);
                return Err(if result.exit_code == 127 { error.with_code("ENOENT") } else { error });
            }
            Ok(RunResult { stdout: result.stdout, stderr: result.stderr })
        })
    })
}

/// The machine's Tailscale, through `create_local_tailscale` with a runner on the machine (only `snapshot`, `serve_proxy` and
/// `unserve` are for calling).
pub fn machine_tailscale(link: Rc<dyn BoxConnection>, located: MachineTailscaleCli, env: Env) -> Rc<dyn LocalTailscale> {
    let user = located.user.clone().unwrap_or_else(|| "user".to_owned());
    let is_root = located.uid == Some(0);
    create_local_tailscale(LocalTailscaleDeps {
        run: Some(remote_tailscale_runner(link, located, env)),
        user: Some(Rc::new(move || user.clone())),
        is_root: Some(Rc::new(move || is_root)),
        // Unused here: only `snapshot`, `serve_proxy` and `unserve` are called.
        ..LocalTailscaleDeps::new(Rc::new(|| DaemonHttpAddress { host: "127.0.0.1".to_owned(), port: 0 }))
    })
}

/// What Orquester recorded creating on the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateServeRecord {
    pub port: u16,
    pub target: ProxyTarget,
}

fn enabled_record(record: &GateServeRecord) -> HttpsRecord {
    HttpsRecord { enabled: true, port: record.port, target: Some(record.target.clone()) }
}

/// `serve.json`'s text; `None` when it is missing or not one.
pub fn parse_gate_serve_record(text: Option<&str>) -> Option<GateServeRecord> {
    let value = json::parse(text.filter(|text| !text.is_empty())?).ok()?;
    let target = parse_proxy_target(value.get("target")?.as_str()?)?;
    let port = value.get("port").and_then(json::num).filter(|port| num::is_integer(*port) && (1.0..=65_535.0).contains(port))?;
    Some(GateServeRecord { port: port as u16, target })
}

/// `serve.json`'s text.
pub fn serialize_gate_serve_record(record: &GateServeRecord) -> String {
    format!("{}\n", json::stringify(&json!({ "port": record.port, "target": record.target.url })))
}

rt::string_enum! {
    /// Why there is no direct tailnet route.
    pub enum GateUnavailableProblem {
        StatusUnreadable = "status-unreadable",
        TailscaleUnavailable = "tailscale-unavailable",
        MissingDns = "missing-dns",
        TailscaleHttpsDisabled = "tailscale-https-disabled",
        ServeUnreadable = "serve-unreadable",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateServeDecision {
    /// No direct tailnet route: Tailscale is missing, down, without HTTPS certificates, or unreadable (`problem` names the fix when
    /// there is one).
    Unavailable { problem: Option<GateUnavailableProblem> },
    /// A route on `port` proxies to the live gate. `adopt`: record it (made before, or moved).
    Serving { port: u16, adopt: bool },
    /// (Re)create Orquester's route on `port`.
    Create { port: u16 },
    /// Every candidate port serves another app: nothing is changed.
    NoPort,
}

/// The argument of [`decide_gate_serve`].
#[derive(Clone, Copy, Debug)]
pub struct GateServeInput<'a> {
    pub snapshot: &'a TailscaleSnapshot,
    /// The gate's loopback listener.
    pub live: &'a ProxyTarget,
    pub record: Option<&'a GateServeRecord>,
    /// Whether the recorded target still answers (probed only when it is not the live gate); `None` when not probed.
    pub record_target_alive: Option<bool>,
}

/// One check's decision about the gate's serve route (pure; `decide_https` and `choose_https_port` are the ownership rules).
pub fn decide_gate_serve(input: &GateServeInput<'_>) -> GateServeDecision {
    let snap = input.snapshot;
    let unavailable = |problem: GateUnavailableProblem| GateServeDecision::Unavailable { problem: Some(problem) };
    if !snap.installed {
        return GateServeDecision::Unavailable { problem: None };
    }
    if !snap.status_known {
        return unavailable(GateUnavailableProblem::StatusUnreadable);
    }
    if !snap.running {
        return unavailable(GateUnavailableProblem::TailscaleUnavailable);
    }
    if snap.dns_name.as_ref().is_none_or(String::is_empty) {
        return unavailable(GateUnavailableProblem::MissingDns);
    }
    if !snap.https_certs {
        return unavailable(GateUnavailableProblem::TailscaleHttpsDisabled);
    }
    if !snap.serve_known {
        return unavailable(GateUnavailableProblem::ServeUnreadable);
    }
    let record = input.record.map(enabled_record);
    let decision = decide_https(&HttpsCheckInput {
        serve_known: true,
        live: Some(input.live),
        record: record.as_ref(),
        routes: &snap.routes,
        record_target_alive: input.record_target_alive,
    });
    let taken = match decision {
        HttpsDecision::Serving { port, adopt } => return GateServeDecision::Serving { port, adopt },
        HttpsDecision::Create { port, .. } => return GateServeDecision::Create { port },
        HttpsDecision::Taken { .. } => true,
        HttpsDecision::Off | HttpsDecision::Unknown | HttpsDecision::HttpOff => false,
    };
    // No record yet, or the recorded port now serves another app: the first free candidate.
    let port = choose_https_port(&ChooseHttpsPortInput {
        record: record.as_ref().filter(|_| taken),
        routes: &snap.routes,
        used_ports: &snap.used_ports,
        candidates: GATE_SERVE_PORTS,
        preview_ports: &IndexSet::new(),
        record_target_alive: input.record_target_alive,
    });
    port.map_or(GateServeDecision::NoPort, |port| GateServeDecision::Create { port })
}

/// The argument of [`own_gate_serve_ports`].
#[derive(Clone, Copy, Debug)]
pub struct OwnGateServePortsInput<'a> {
    pub live: Option<&'a ProxyTarget>,
    pub record: Option<&'a GateServeRecord>,
    pub routes: &'a [ServeRoute],
}

/// The serve ports Orquester may remove when the gate stops: its own only.
pub fn own_gate_serve_ports(input: &OwnGateServePortsInput<'_>) -> Vec<u16> {
    own_https_routes(&OwnHttpsRoutesInput { live: input.live, record: input.record.map(enabled_record).as_ref(), routes: input.routes })
}

/// What [`gate_serve_problem`] explains: a decision without a route, or a change that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GateServeProblemInput {
    Unavailable { problem: Option<GateUnavailableProblem> },
    NoPort,
    Permission { user: String, mac_app: bool, command: String },
    Failed { message: String, command: String },
}

/// The problem a decision or a failed change leaves for the owner, naming the machine and the fix; `None` when none.
pub fn gate_serve_problem(input: &GateServeProblemInput, machine: &str) -> Option<MachineProblem> {
    let fallback = "its simulators stream through Orquester instead of directly";
    let (code, message, fix) = match input {
        GateServeProblemInput::Unavailable { problem } => match (*problem)? {
            unreadable @ (GateUnavailableProblem::StatusUnreadable | GateUnavailableProblem::ServeUnreadable) => {
                let status = if unreadable == GateUnavailableProblem::StatusUnreadable { "Tailscale status" } else { "Tailscale Serve configuration" };
                let message = format!("Orquester couldn't read the {status} on {machine}, so {fallback}. Orquester will retry automatically.");
                (MachineProblemCode::TailscaleUnavailable, message, None)
            }
            GateUnavailableProblem::TailscaleUnavailable => (
                MachineProblemCode::TailscaleUnavailable,
                format!("Tailscale on {machine} isn't connected, so {fallback}."),
                Some(format!("Connect to Tailscale on {machine} and sign in if prompted.")),
            ),
            GateUnavailableProblem::MissingDns => (
                MachineProblemCode::TailscaleUnavailable,
                format!("Tailscale didn't report a MagicDNS name for {machine}, so {fallback}."),
                Some("Check MagicDNS on the DNS page of the Tailscale admin console.".to_owned()),
            ),
            GateUnavailableProblem::TailscaleHttpsDisabled => (
                MachineProblemCode::TailscaleHttpsDisabled,
                format!("{machine} has no Tailscale HTTPS certificate, so {fallback}."),
                Some("Turn on HTTPS Certificates in the Tailscale admin console (DNS page); Orquester then sets the direct route up by itself.".to_owned()),
            ),
        },
        GateServeProblemInput::NoPort => {
            let ports = GATE_SERVE_PORTS.iter().map(u16::to_string).collect::<Vec<_>>().join(", ");
            (
                MachineProblemCode::ServePortTaken,
                format!("Every port Orquester tries for {machine}'s direct stream ({ports}) already serves another app, so {fallback}."),
                Some(format!("Free one of them on {machine} (tailscale serve status shows what each serves); Orquester never takes another app's port.")),
            )
        }
        GateServeProblemInput::Permission { user, mac_app: true, command } => (
            MachineProblemCode::TailscaleNotOperator,
            format!("The Tailscale app on {machine} doesn't let {user} change what it serves, so {fallback}."),
            Some(format!("Sign in to the Tailscale app on {machine} as {user}, or run {command} there.")),
        ),
        GateServeProblemInput::Permission { user, mac_app: false, .. } => (
            MachineProblemCode::TailscaleNotOperator,
            format!("Tailscale on {machine} doesn't let {user} change what it serves, and sudo there needs a password, so {fallback}."),
            Some(format!("On {machine}: sudo tailscale set --operator={user}")),
        ),
        GateServeProblemInput::Failed { message, command } => (
            MachineProblemCode::TailscaleUnavailable,
            format!("tailscale serve failed on {machine} ({message}), so {fallback}."),
            Some(format!("On {machine}: {command}")),
        ),
    };
    Some(MachineProblem { code, machine_id: None, message, fix })
}

#[cfg(test)]
#[path = "serve_test.rs"]
mod serve_test;
