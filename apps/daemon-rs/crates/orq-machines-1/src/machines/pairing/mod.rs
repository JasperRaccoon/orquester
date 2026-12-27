//! Port of apps/daemon/src/machines/pairing/index.ts
//!
//! "Pair over SSH" (tailnet machines spec §4.2 items 1–5, §4.9, §4.10): the [`MachinePairingPort`] the machines registry calls from its owner-only
//! `pair-ssh` route.
//!
//! 1. **Where and as whom.** The machine's `~/.ssh/config` alias — the owner's, else the first literal `Host` in the daemon user's `~/.ssh/config` that
//!    `ssh -G` resolves to the machine's MagicDNS name or a tailnet IP — else its MagicDNS name, else its first tailnet IP; the owner's user, port and
//!    identity file overrides on top (the request's win over the saved ones). With no alias, the daemon user's `~/.ssh/id_ed25519` is offered first. A
//!    user must be known: given, or set by `~/.ssh/config` for that host (`ssh -G`); otherwise the owner is asked for one rather than guessing this
//!    server's own user name.
//! 2. **Host key.** A first `ssh` with `StrictHostKeyChecking=yes` against the daemon user's own known_hosts: a known, matching key goes straight on; a
//!    changed one blocks pairing. An unknown one is fetched by an `ssh` run with every authentication method off that writes it into a throwaway
//!    known_hosts. When `ssh` connects directly (no proxy) to the machine's own MagicDNS name or tailnet IP, Tailscale's WireGuard session has already
//!    authenticated that node, so the offered key is pinned without asking. Otherwise it is answered as `confirm-host-key`, and the confirming call
//!    fetches it again and goes on only if it is the confirmed fingerprint. Either way exactly that key is pinned in a throwaway known_hosts for the
//!    rest of the run (strict checking), and the daemon user's own known_hosts is never written.
//! 3. **The bootstrap.** A `pairing` BYO record and its unattended pairing script (`byo.add_for_ssh`) with the daemon URL filled in: the daemon's tailnet
//!    HTTPS URL for a tailnet peer while `tailscale serve` routes to it, else the configured route. The script, which carries the bootstrap token, goes
//!    over stdin to `sh -s`: no secret is in any argv, here or on the machine. It probes and fixes the machine (linger, `/dev/kvm`, OOM protection;
//!    developer mode and Xcode on macOS) with `sudo -n` only, and installs `orq-agent`, which then connects on its own.
//!
//!    **Windows** (the registry says so, and `echo %OS%` answers `Windows_NT` from cmd.exe, or `%OS%` from a PowerShell login shell): the PowerShell
//!    script goes over stdin to `WINDOWS_PAIRING_COMMAND` instead. It needs an administrator (elevated over SSH without a prompt, which is what
//!    `sudo.passwordless` means there: `orq-agent` then runs as LocalSystem), installs the OrqAgent service and the desktop-session helper's logon task,
//!    and probes the Windows Hypervisor Platform and the desktop session ([`probe`]). It prints ASCII only, so the console's code page can't garble what
//!    is parsed here. No OOM protection on Windows (§4.9.3).
//! 4. **Result.** `pairing` once the script succeeded; otherwise the record is removed and the failure classified ([`classify`]). The probe's findings
//!    stay in [`MachinePairingPort::last_probe`] (in memory: the next pairing probes again).
//!
//! Raw `ssh` output is never logged or returned: problems carry fixed text naming the machine and the fix.
pub mod classify;
pub mod host_keys;
pub mod probe;
pub mod runner;

pub use classify::classify_ssh_failure;
pub use runner::{SshProcessRunner, SshRunResult};

use async_trait::async_trait;
use classify::SshFailureContext;
use host_keys::{KnownHostKey, parse_known_hosts, preferred_host_key};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BoxConnectionMode, BoxLocalTailscale, ByoMachineKind, MachineOs, MachineProblem, MachineProblemCode, MachineSshHostKey, MachineSummary,
    PairMachineOverSshRequest, PairMachineOverSshResponse,
};
use orq_boxes_service_2::boxes::service::byo::{ByoSshMachines, ByoSshPairing, ByoSshPairingRequest};
use orq_boxes_service_2::machines::ports::{MachinePairingPort, MachineProbeResult, MachineTarget};
use orq_boxes_temporary_1::boxes::bootstrap::bootstrap::WINDOWS_PAIRING_COMMAND;
use orq_root_4::boxes::service::errors::BoxError;
use probe::{ProbeContext, bootstrap_error_line, parse_probe_lines, probe_result};
use rt::console::Logger;
use rt::fs::{self, RmOptions, WriteFileOptions};
use rt::net::is_ip;
use rt::path::join;
use rt::time::now_ms;
use rt::{Error, LocalBoxFuture, Regex, Result, date, os, re, str16};
use runner::SshRunOptions;
use std::cell::RefCell;
use std::rc::Rc;

/// The route a paired machine is told to dial (TS `{ mode, daemonUrl }`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingRoute {
    pub mode: BoxConnectionMode,
    pub daemon_url: String,
}

/// What [`create_machine_pairing`] uses. `None` takes the default.
#[derive(Clone)]
pub struct MachinePairingDeps {
    pub byo: Rc<dyn ByoSshMachines>,
    /// The configured route bring-your-own machines dial (`BoxSettings::route(byo)`); fails with a `BoxError` when there is none.
    pub byo_route: Rc<dyn Fn() -> Result<PairingRoute>>,
    /// The daemon host's Tailscale, read only: `LocalTailscale::state` (TS `Pick<LocalTailscale, "state">`); `None` when unavailable.
    pub local_tailscale: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, BoxLocalTailscale>>>,
    /// The machine as the registry shows it, for the `pairing` answer.
    pub summarize: Rc<dyn Fn(&str) -> Result<MachineSummary>>,
    /// `(machine_id, box_id)`: the BYO record pairing just created for a machine, before its bootstrap runs (`orq-agent` may connect before `ssh`
    /// returns). On failure the record is removed again.
    pub link_box: Option<Rc<dyn Fn(String, String) -> LocalBoxFuture<'static, Result<()>>>>,
    /// The daemon user's home (for `~/.ssh/id_ed25519`); default `os.homedir()`.
    pub home: Option<String>,
    /// The daemon user's name (what `ssh` would fall back to); default `os.userInfo().username`.
    pub local_user: Option<String>,
    /// Default `ssh` on PATH.
    pub ssh_binary: Option<String>,
    /// Default [`runner::spawn_ssh_runner`].
    pub run: Option<SshProcessRunner>,
    /// Where the throwaway known_hosts files go; default `os.tmpdir()`.
    pub temp_dir: Option<String>,
    /// Epoch ms (default: the clock).
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Only `warn` is used.
    pub logger: Rc<dyn Logger>,
}

const CONNECT_TIMEOUT_SECONDS: i64 = 15;
const CONFIG_TIMEOUT_MS: i64 = 10_000;
const PREFLIGHT_TIMEOUT_MS: i64 = 60_000;
/// The script downloads `orq-agent` (giving up after 3 min) and installs it.
const BOOTSTRAP_TIMEOUT_MS: i64 = 10 * 60_000;

fn user_pattern() -> &'static Regex {
    re!(r"^[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}\$?$")
}
fn alias_pattern() -> &'static Regex {
    re!(r"^[A-Za-z0-9_][A-Za-z0-9_.@%+-]{0,127}$")
}
fn host_pattern() -> &'static Regex {
    re!(r"^[A-Za-z0-9][A-Za-z0-9.-]{0,252}$")
}

/// Options of every run: never interactive, no reuse of a shared connection, no forwardings, no writes to ~/.ssh.
fn common_options() -> Vec<String> {
    let mut args = vec!["-T".to_owned()];
    args.extend(options(&[
        "BatchMode=yes",
        &format!("ConnectTimeout={CONNECT_TIMEOUT_SECONDS}"),
        "ServerAliveInterval=15",
        "ServerAliveCountMax=4",
        "ControlMaster=no",
        "ControlPath=none",
        "UpdateHostKeys=no",
        "ClearAllForwardings=yes",
        "ForwardAgent=no",
        "ForwardX11=no",
        "PermitLocalCommand=no",
        "LogLevel=ERROR",
    ]));
    args
}
/// `-o` before each option.
fn options(list: &[&str]) -> Vec<String> {
    list.iter().flat_map(|option| ["-o".to_owned(), (*option).to_owned()]).collect()
}
/// ssh option values are split on whitespace unless quoted.
fn option_path(path: &str) -> String {
    format!("\"{path}\"")
}

struct Plan {
    name: String,
    destination: String,
    /// `-p`, `-l`, `-i`, as overridden.
    overrides: Vec<String>,
    /// `ssh` connects straight to the machine's tailnet name or IP: Tailscale vouches for the peer.
    tailnet_direct: bool,
    context: SshFailureContext,
}

/// The pairing port over `deps`.
pub fn create_machine_pairing(deps: MachinePairingDeps) -> Rc<dyn MachinePairingPort> {
    Rc::new(MachinePairing {
        run: deps.run.clone().unwrap_or_else(runner::spawn_ssh_runner),
        ssh: deps.ssh_binary.clone().unwrap_or_else(|| "ssh".to_owned()),
        home: deps.home.clone().unwrap_or_else(os::homedir),
        // Without a passwd entry TS throws here; `ssh` itself then refuses to run.
        local_user: deps.local_user.clone().unwrap_or_else(|| os::user_info().map(|user| user.username).unwrap_or_default()),
        now: deps.now.clone().unwrap_or_else(|| Rc::new(now_ms)),
        deps,
        probes: RefCell::default(),
        in_flight: RefCell::default(),
    })
}

struct MachinePairing {
    deps: MachinePairingDeps,
    run: SshProcessRunner,
    ssh: String,
    home: String,
    local_user: String,
    now: Rc<dyn Fn() -> i64>,
    /// Machine id → its latest probe.
    probes: RefCell<IndexMap<String, MachineProbeResult>>,
    /// Machine ids being paired now.
    in_flight: RefCell<IndexSet<String>>,
}

/// What stops a pairing, as its answer; the outer `Result` is what TS rejects with.
type Step<T> = Result<std::result::Result<T, PairMachineOverSshResponse>>;

fn problem_of(target: &MachineTarget, code: MachineProblemCode, message: impl Into<String>, fix: Option<String>) -> MachineProblem {
    MachineProblem { code, machine_id: Some(target.machine_id.clone()), message: message.into(), fix: fix.filter(|fix| !fix.is_empty()) }
}
fn failed(problem: MachineProblem) -> PairMachineOverSshResponse {
    PairMachineOverSshResponse::Failed { problem }
}
fn fail(target: &MachineTarget, code: MachineProblemCode, message: impl Into<String>, fix: &str) -> PairMachineOverSshResponse {
    failed(problem_of(target, code, message, Some(fix.to_owned())))
}

impl MachinePairing {
    async fn ssh(&self, args: Vec<String>, options: SshRunOptions) -> Result<SshRunResult> {
        (self.run)(self.ssh.clone(), args, options).await
    }

    /// Where to connect and as whom; a failed answer when the inputs can't make a connection.
    async fn plan(&self, target: &MachineTarget, request: &PairMachineOverSshRequest) -> Step<Plan> {
        use MachineProblemCode::{PairBootstrapFailed, SshAuthRefused, SshResolveFailed, SshUnreachable};
        let machine = &target.name;
        let name = request.name.as_deref().map(str16::trim).filter(|name| !name.is_empty()).unwrap_or(machine).to_owned();
        if !matches!(target.os, MachineOs::Linux | MachineOs::Macos | MachineOs::Windows) {
            return Ok(Err(fail(target, PairBootstrapFailed, format!("{machine} doesn't run Linux, macOS or Windows, so it can't be paired."), "")));
        }
        if target.box_id.is_some() {
            let fix = format!("Remove {machine} first to pair it again.");
            return Ok(Err(fail(target, PairBootstrapFailed, format!("{machine} is paired already."), &fix)));
        }
        let alias = match request.ssh_alias.clone().or_else(|| target.ssh.ssh_alias.clone().flatten()) {
            Some(alias) => Some(alias),
            None => self.config_alias_for(target).await?,
        };
        let user = request.user.clone().or_else(|| target.ssh.user.clone().flatten());
        let port = request.port.or(target.ssh.port.flatten());
        let identity = request.identity_file.clone().or_else(|| target.ssh.identity_file.clone().flatten());
        if let Some(alias) = alias.as_deref().filter(|alias| !alias_pattern().test(alias)) {
            let message = format!("\"{}\" isn't a usable ~/.ssh/config alias for {machine}.", str16::slice(alias, 0, 80));
            return Ok(Err(fail(target, SshResolveFailed, message, "Use the alias's Host name exactly as in ~/.ssh/config.")));
        }
        if let Some(user) = user.as_deref().filter(|user| !user_pattern().test(user)) {
            let message = format!("\"{}\" isn't a valid user name for {machine}.", str16::slice(user, 0, 80));
            return Ok(Err(fail(target, SshAuthRefused, message, "Enter the account name you log in to it with.")));
        }
        if let Some(port) = port.filter(|port| !(1..=65_535).contains(port)) {
            let message = format!("{} isn't a valid SSH port for {machine}.", str16::slice(&port.to_string(), 0, 12));
            return Ok(Err(fail(target, SshUnreachable, message, "Use a port from 1 to 65535 (SSH's default is 22).")));
        }
        let mut identity_file = None;
        if let Some(identity) = identity {
            if !identity.starts_with('/') || re!(r"[\u0000-\u001f\u007f]").test(&identity) {
                let message = format!("The identity file for {machine} must be an absolute path on the Orquester server.");
                return Ok(Err(fail(target, SshAuthRefused, message, "")));
            }
            if !readable(&identity).await {
                let message = format!("The identity file {identity} for {machine} doesn't exist on the Orquester server (or can't be read).");
                return Ok(Err(fail(target, SshAuthRefused, message, "Give the path of a private key the Orquester server's user can read.")));
            }
            identity_file = Some(identity);
        } else if alias.is_none() {
            let fallback = join(&[&self.home, ".ssh", "id_ed25519"]);
            if readable(&fallback).await {
                identity_file = Some(fallback);
            }
        }
        let address = alias.clone().or_else(|| target.dns_name.clone()).or_else(|| target.tailnet_ips.first().cloned());
        let Some(address) = address.filter(|address| alias.is_some() || host_pattern().test(address) || is_ip(address) != 0) else {
            let message = format!("{machine} has no tailnet name or address to connect to.");
            return Ok(Err(fail(target, SshResolveFailed, message, "Pair it through an ~/.ssh/config alias.")));
        };
        let mut overrides: Vec<String> = vec![];
        if let Some(port) = port {
            overrides.extend(["-p".to_owned(), port.to_string()]);
        }
        if let Some(user) = &user {
            overrides.extend(["-l".to_owned(), user.clone()]);
        }
        if let Some(identity_file) = &identity_file {
            overrides.extend(["-i".to_owned(), identity_file.clone()]);
        }

        // What ssh will really use, after ~/.ssh/config.
        let mut args = vec!["-G".to_owned()];
        args.extend(overrides.iter().cloned());
        args.extend(["--".to_owned(), address.clone()]);
        let config = self.ssh(args, SshRunOptions { input: None, timeout_ms: CONFIG_TIMEOUT_MS }).await?;
        let resolved = parse_ssh_config(&config.stdout);
        let mut context = SshFailureContext {
            machine_id: target.machine_id.clone(),
            machine_name: machine.clone(),
            destination: address.clone(),
            user: user.clone(),
            port: port.or(resolved.port.filter(|port| *port != 22)),
            identity_file,
        };
        if config.code != Some(0) {
            let problem = classify_ssh_failure(&SshRunResult { code: Some(255), ..config }, &context).unwrap_or_else(|| {
                problem_of(target, SshResolveFailed, format!("The Orquester server's ~/.ssh/config can't be read for {machine}."), None)
            });
            return Ok(Err(failed(problem)));
        }
        if user.is_none() {
            // ssh falls back to this server's own user: only an alias or a config entry may choose that.
            if alias.is_none() && resolved.user.as_ref().is_none_or(|user| *user == self.local_user) {
                let fix = format!(
                    "Enter the SSH user for {machine} (the account you log in to it with), or set one in an ~/.ssh/config alias, and pair again."
                );
                return Ok(Err(fail(target, SshAuthRefused, format!("Orquester doesn't know which user to log in to {machine} as."), &fix)));
            }
            context.user = resolved.user;
        }
        let tailnet_direct = !resolved.proxied
            && resolved.hostname.is_some_and(|hostname| {
                target.dns_name.as_deref().is_some_and(|dns_name| hostname == plain_host(dns_name)) || target.tailnet_ips.contains(&hostname)
            });
        Ok(Ok(Plan { name, destination: address, overrides, tailnet_direct, context }))
    }

    /// The first literal `Host` in `~/.ssh/config` that `ssh -G` resolves to the machine's tailnet name or IP.
    async fn config_alias_for(&self, target: &MachineTarget) -> Result<Option<String>> {
        let mut wanted: IndexSet<String> = target.tailnet_ips.iter().cloned().collect();
        if let Some(dns_name) = target.dns_name.as_deref().filter(|name| !name.is_empty()) {
            wanted.insert(plain_host(dns_name));
        }
        if wanted.is_empty() {
            return Ok(None);
        }
        let text = fs::read_file_to_string(&join(&[&self.home, ".ssh", "config"])).await.unwrap_or_default();
        for name in literal_hosts(&text) {
            let args = vec!["-G".to_owned(), "--".to_owned(), name.clone()];
            let config = self.ssh(args, SshRunOptions { input: None, timeout_ms: CONFIG_TIMEOUT_MS }).await?;
            let hostname = if config.code == Some(0) { parse_ssh_config(&config.stdout).hostname } else { None };
            if hostname.is_some_and(|hostname| wanted.contains(&hostname)) {
                return Ok(Some(name));
            }
        }
        Ok(None)
    }

    fn ssh_args(&self, plan: &Plan, host_keys: &[String], command: &str) -> Vec<String> {
        let mut args = common_options();
        args.extend(host_keys.iter().chain(&plan.overrides).cloned());
        args.extend(["--".to_owned(), plan.destination.clone(), command.to_owned()]);
        args
    }

    async fn preflight(&self, plan: &Plan, host_keys: &[String], command: &str) -> Result<SshRunResult> {
        self.ssh(self.ssh_args(plan, host_keys, command), SshRunOptions { input: None, timeout_ms: PREFLIGHT_TIMEOUT_MS }).await
    }

    /// `ssh` with every authentication method off: it records the offered host key into `file`, then fails to log in.
    async fn fetch_host_key(&self, plan: &Plan, file: &str) -> Result<(Vec<KnownHostKey>, SshRunResult)> {
        let options = options(&[
            "StrictHostKeyChecking=accept-new",
            &format!("UserKnownHostsFile={}", option_path(file)),
            "GlobalKnownHostsFile=/dev/null",
            "HashKnownHosts=no",
            "CheckHostIP=no",
            "IdentityAgent=none",
            "PubkeyAuthentication=no",
            "PasswordAuthentication=no",
            "KbdInteractiveAuthentication=no",
            "GSSAPIAuthentication=no",
            "HostbasedAuthentication=no",
            "PreferredAuthentications=publickey",
        ]);
        let result = self.preflight(plan, &options, "true").await?;
        let text = fs::read_file_to_string(file).await.unwrap_or_default();
        Ok((parse_known_hosts(&text), result))
    }

    async fn pair(&self, target: &MachineTarget, request: &PairMachineOverSshRequest) -> Result<PairMachineOverSshResponse> {
        let plan = match self.plan(target, request).await? {
            Ok(plan) => plan,
            Err(answer) => return Ok(answer),
        };
        let temp_dir = self.deps.temp_dir.clone().unwrap_or_else(os::tmpdir);
        let dir = fs::mkdtemp(&join(&[&temp_dir, "orq-pair-"])).await?;
        let answer = self.pair_in(&dir, target, request, &plan).await;
        let _ = fs::rm(&dir, RmOptions::RECURSIVE_FORCE).await;
        answer
    }

    /// The runs themselves, with `dir` for the throwaway known_hosts files.
    async fn pair_in(&self, dir: &str, target: &MachineTarget, request: &PairMachineOverSshRequest, plan: &Plan) -> Result<PairMachineOverSshResponse> {
        use MachineProblemCode::{PairBootstrapFailed, SshHostKeyChanged, SshHostKeyUnknown, SshUnreachable};
        let name = &target.name;
        let windows = target.os == MachineOs::Windows;
        // Win32-OpenSSH runs commands with cmd.exe (or PowerShell): no uname there.
        let os_command = if windows { "echo %OS%" } else { "uname -s" };
        let classify = |result: &SshRunResult| if result.code == Some(0) { None } else { classify_ssh_failure(result, &plan.context) };
        let mut host_keys = options(&["StrictHostKeyChecking=yes"]);
        let mut preflight = self.preflight(plan, &host_keys, os_command).await?;
        let mut problem = classify(&preflight);
        if problem.as_ref().is_some_and(|problem| problem.code == SshHostKeyUnknown) {
            let (keys, result) = self.fetch_host_key(plan, &join(&[dir, "offered"])).await?;
            let Some(key) = preferred_host_key(&keys) else {
                return Ok(failed(classify_ssh_failure(&result, &plan.context).unwrap_or_else(|| {
                    let message = format!("The Orquester server couldn't read the SSH host key of {name}.");
                    problem_of(target, SshUnreachable, message, Some("Check that its SSH server is running, then pair again.".to_owned()))
                })));
            };
            let confirmed = request.accept_host_key_fingerprint.as_deref().map(str16::trim).filter(|fingerprint| !fingerprint.is_empty());
            let Some(accepted) = confirmed.or(plan.tailnet_direct.then_some(key.fingerprint.as_str())) else {
                let (key_type, fingerprint) = (key.key_type.clone(), key.fingerprint.clone());
                return Ok(PairMachineOverSshResponse::ConfirmHostKey {
                    host_key: MachineSshHostKey { key_type, fingerprint, host: plan.destination.clone() },
                });
            };
            let pinned: Vec<&str> = keys.iter().filter(|key| key.fingerprint == accepted).map(|key| key.line.as_str()).collect();
            if pinned.is_empty() {
                let message =
                    format!("The SSH host key {name} offers now ({}) isn't the one you confirmed, so pairing is blocked.", key.fingerprint);
                let fix = format!(
                    "If {name} was just reinstalled, pair again and confirm its current fingerprint; otherwise someone may be intercepting the connection."
                );
                return Ok(fail(target, SshHostKeyChanged, message, &fix));
            }
            let pinned_file = join(&[dir, "pinned"]);
            fs::write_file_with(&pinned_file, format!("{}\n", pinned.join("\n")), WriteFileOptions::new().mode(0o600)).await?;
            host_keys.extend(options(&[
                &format!("UserKnownHostsFile={}", option_path(&pinned_file)),
                "GlobalKnownHostsFile=/dev/null",
                "CheckHostIP=no",
            ]));
            preflight = self.preflight(plan, &host_keys, os_command).await?;
            problem = classify(&preflight);
        }
        if let Some(problem) = problem {
            return Ok(failed(problem));
        }
        if preflight.code != Some(0) {
            let fix = format!("Check {}'s login shell on {name}.", plan.context.user.as_deref().unwrap_or("the user"));
            return Ok(fail(target, PairBootstrapFailed, format!("{name} accepted the SSH login but couldn't run a shell command."), &fix));
        }
        let uname = re!(r"\s+").split(str16::trim(&preflight.stdout)).last().copied().unwrap_or("");
        let kind = match (windows, uname) {
            (true, "Windows_NT" | "%OS%") => ByoMachineKind::Windows,
            (false, "Linux") => ByoMachineKind::Linux,
            (false, "Darwin") => ByoMachineKind::Macos,
            (true, _) => {
                let message = format!("{name} answered the SSH login, but not like Windows' OpenSSH server, so it can't be paired over SSH.");
                let fix = format!(
                    "Pair it with the copy-paste command from Settings → Plugins → Ephemeral AI VMs → Add your machine, in an administrator PowerShell on {name}."
                );
                return Ok(fail(target, PairBootstrapFailed, message, &fix));
            }
            (false, _) => {
                return Ok(fail(target, PairBootstrapFailed, format!("{name} doesn't run Linux or macOS, so it can't be paired over SSH."), ""));
            }
        };

        let prepared = async {
            let route = self.daemon_route(target).await?;
            let request = ByoSshPairingRequest { kind, name: plan.name.clone(), daemon_url: route.daemon_url, connect_route: route.mode };
            self.deps.byo.add_for_ssh(request).await
        };
        let ByoSshPairing { box_id, script } = match prepared.await {
            Ok(pairing) => pairing,
            Err(error) => {
                let message = format!("Orquester couldn't prepare the pairing of {name}: {}", user_message(&error));
                return Ok(fail(target, PairBootstrapFailed, message, ""));
            }
        };
        let answer = self.bootstrap(target, plan, &host_keys, kind, &box_id, script).await;
        if answer.is_err() {
            let _ = self.deps.byo.remove(&box_id).await;
        }
        answer
    }

    /// Runs the pairing script on the machine; a failed run's record is removed again (by the caller when this fails).
    async fn bootstrap(
        &self,
        target: &MachineTarget,
        plan: &Plan,
        host_keys: &[String],
        kind: ByoMachineKind,
        box_id: &str,
        script: String,
    ) -> Result<PairMachineOverSshResponse> {
        use MachineProblemCode::{PairBootstrapFailed, SudoUnavailable};
        let (name, machine_id) = (&target.name, &target.machine_id);
        if let Some(link_box) = &self.deps.link_box {
            link_box(machine_id.clone(), box_id.to_owned()).await?;
        }
        let command = if kind == ByoMachineKind::Windows { WINDOWS_PAIRING_COMMAND } else { "sh -s" };
        let run = SshRunOptions { input: Some(script), timeout_ms: BOOTSTRAP_TIMEOUT_MS };
        let result = self.ssh(self.ssh_args(plan, host_keys, command), run).await?;
        let output = format!("{}\n{}", result.stderr, result.stdout);
        let facts = parse_probe_lines(&output);
        if !facts.is_empty() {
            let context = ProbeContext {
                machine_id: machine_id.clone(),
                machine_name: name.clone(),
                user: plan.context.user.clone().unwrap_or_else(|| self.local_user.clone()),
            };
            let probe = probe_result(&facts, &context, &date::iso((self.now)()));
            self.probes.borrow_mut().insert(machine_id.clone(), probe);
        }
        if result.code == Some(0) && !result.timed_out {
            return Ok(PairMachineOverSshResponse::Pairing { machine: (self.deps.summarize)(machine_id)? });
        }
        if let Err(error) = self.deps.byo.remove(box_id).await {
            self.deps.logger.warn(&format!("Machine {machine_id}: could not remove the failed pairing's record {}", user_message(&error)));
        }
        if result.timed_out {
            let message = format!("The pairing script on {name} didn't finish within {} minutes.", BOOTSTRAP_TIMEOUT_MS / 60_000);
            return Ok(fail(target, PairBootstrapFailed, message, &format!("Check that {name} can reach the Orquester server, then pair again.")));
        }
        if (result.code == Some(255) || result.spawn_error.is_some())
            && let Some(problem) = classify_ssh_failure(&result, &plan.context)
        {
            return Ok(failed(problem));
        }
        if kind == ByoMachineKind::Windows && facts.get("sudo").is_some_and(|sudo| sudo == "no") {
            let user = plan.context.user.as_deref().unwrap_or("the SSH user");
            let message = format!("{user} isn't an administrator on {name}, so orq-agent can't be installed as a Windows service there.");
            let fix = format!("Pair over SSH as an administrator of {name}, or add {user} to its Administrators group, then pair again.");
            return Ok(fail(target, SudoUnavailable, message, &fix));
        }
        let message = match bootstrap_error_line(&output).filter(|reason| !reason.is_empty()) {
            Some(reason) => format!("Pairing {name} failed: {reason}."),
            None => {
                let code = result.code.map_or_else(|| "unknown".to_owned(), |code| code.to_string());
                format!("The pairing script on {name} stopped (exit {code}).")
            }
        };
        let fix = format!("Fix it on {name}, then pair again (or pair it with the copy-paste command to see the whole output).");
        Ok(fail(target, PairBootstrapFailed, message, &fix))
    }

    /// The daemon's tailnet HTTPS URL for a tailnet peer while `tailscale serve` routes to it, else the configured route.
    async fn daemon_route(&self, target: &MachineTarget) -> Result<PairingRoute> {
        let peer = target.dns_name.is_some() || !target.tailnet_ips.is_empty();
        if peer && let Some(state) = &self.deps.local_tailscale {
            let local = state().await;
            if let Some(daemon_url) = local.suggested_url.filter(|url| local.running && local.serving && !url.is_empty()) {
                return Ok(PairingRoute { mode: BoxConnectionMode::Tailscale, daemon_url });
            }
        }
        (self.deps.byo_route)()
    }
}
#[async_trait(?Send)]
impl MachinePairingPort for MachinePairing {
    async fn pair_over_ssh(&self, target: MachineTarget, request: PairMachineOverSshRequest) -> Result<PairMachineOverSshResponse> {
        if !self.in_flight.borrow_mut().insert(target.machine_id.clone()) {
            let message = format!("A pairing of {} is already running.", target.name);
            return Ok(fail(&target, MachineProblemCode::PairBootstrapFailed, message, "Wait for it to finish."));
        }
        let answer = self.pair(&target, &request).await;
        self.in_flight.borrow_mut().shift_remove(&target.machine_id);
        answer
    }
    fn last_probe(&self, machine_id: &str) -> Option<MachineProbeResult> {
        self.probes.borrow().get(machine_id).cloned()
    }
}

async fn readable(path: &str) -> bool {
    fs::access(path, fs::constants::R_OK).await.is_ok()
}

/// A host name as `ssh -G` answers are compared: lower case, without the trailing dot.
fn plain_host(name: &str) -> String {
    let name = name.to_lowercase();
    name.strip_suffix('.').map(str::to_owned).unwrap_or(name)
}

/// The `Host` names of an ssh config that are single hosts (no `*`, `?` or `!` patterns), in file order.
fn literal_hosts(text: &str) -> Vec<String> {
    let mut names = IndexSet::new();
    for line in text.split('\n') {
        let line = re!(r"#.*$").replace(line, "");
        let Some(hosts) = re!(r"^\s*Host\s+(.+?)\s*$", "i").exec(&line) else { continue };
        names.extend(re!(r"\s+").split(hosts.str(1)).into_iter().filter(|name| alias_pattern().test(name)).map(str::to_owned));
    }
    names.into_iter().collect()
}

/// `ssh -G`'s answer: only the fields pairing reads.
#[derive(Default)]
struct SshConfig {
    user: Option<String>,
    port: Option<i64>,
    hostname: Option<String>,
    /// A ProxyJump or ProxyCommand is set.
    proxied: bool,
}
fn parse_ssh_config(text: &str) -> SshConfig {
    let mut config = SshConfig::default();
    for line in text.split('\n') {
        let [key, value] = re!(r"\s+").split_limit(str16::trim(line), 2)[..] else { continue };
        match key {
            "user" if user_pattern().test(value) => config.user = Some(value.to_owned()),
            "port" if re!(r"^\d{1,5}$").test(value) => config.port = value.parse().ok(),
            "hostname" if !value.is_empty() => config.hostname = Some(plain_host(value)),
            "proxyjump" | "proxycommand" if !value.is_empty() && value != "none" => config.proxied = true,
            _ => {}
        }
    }
    config
}

/// A thrown error's user-facing message: `BoxError`s are written for the owner; anything else is generic.
fn user_message(error: &Error) -> &str {
    if error.is::<BoxError>() { error.message() } else { "an internal error occurred" }
}

#[cfg(test)]
#[path = "index_test.rs"]
mod index_test;
