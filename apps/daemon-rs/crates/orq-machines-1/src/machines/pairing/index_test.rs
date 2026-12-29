//! Port of apps/daemon/src/machines/pairing/index.test.ts
use super::*;
use rt::console::silent;
use rt::testing::{TempDir, fixture, temp_dir};
use serde_json::json;
use std::collections::HashMap;

const TOKEN: &str = "box-abc123456.TOKEN_must_never_reach_argv_0123456789";
const ADDRESS: &str = "100.92.198.117";
const KEY_TYPE: &str = "ssh-ed25519";
/// A real Ed25519 host key and the fingerprint `ssh-keygen -lf` printed for it.
const HOST_KEY: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIF2yDQMxuTW0VR4E804wzM5NJ4Xa3tzQR+ahAyE/L2oR";
const FINGERPRINT: &str = "SHA256:jDUWHfSCT09ftdjDyqdZjIJqXXbSih8YbxSd+b/N60A";

fn script() -> String {
    format!("#!/bin/sh\nT='{TOKEN}'\n")
}
fn host_line() -> String {
    format!("{ADDRESS} {KEY_TYPE} {HOST_KEY}")
}

/// What the daemon user's own known_hosts says about the machine.
#[derive(Clone, Copy, PartialEq)]
enum Known {
    Unknown,
    Same,
    Changed,
}

#[derive(Clone)]
struct FakeMachine {
    known: Known,
    /// `ssh -G`'s `user` (the daemon user's name when nothing in ~/.ssh/config sets one).
    config_user: &'static str,
    /// The rest of `ssh -G`'s answer: where ssh really connects, and any proxy. Default: straight to [`ADDRESS`].
    config_route: String,
    /// `ssh -G <alias>`'s whole answer per `~/.ssh/config` alias.
    aliases: HashMap<&'static str, String>,
    bootstrap: SshRunResult,
    /// Win32-OpenSSH with cmd.exe as the login shell, instead of a POSIX machine.
    windows: bool,
}
impl Default for FakeMachine {
    fn default() -> Self {
        Self {
            known: Known::Unknown,
            config_user: "orquester",
            config_route: format!("hostname {ADDRESS}"),
            aliases: HashMap::new(),
            bootstrap: ran(0, "orq-bootstrap: done\n"),
            windows: false,
        }
    }
}

fn ran(code: i64, stderr: &str) -> SshRunResult {
    SshRunResult { code: Some(code), stderr: stderr.to_owned(), ..Default::default() }
}
fn ok(stdout: &str) -> SshRunResult {
    SshRunResult { code: Some(0), stdout: stdout.to_owned(), ..Default::default() }
}

#[derive(Clone)]
struct Call {
    args: Vec<String>,
    input: Option<String>,
    /// The known_hosts file `ssh` was pointed at, as it was during the call.
    known_hosts: Option<String>,
}
impl Call {
    fn command(&self) -> &str {
        self.args.last().unwrap()
    }
    fn has(&self, arg: &str) -> bool {
        self.args.iter().any(|known| known == arg)
    }
}
type Calls = Rc<RefCell<Vec<Call>>>;

/// `ssh` as OpenSSH behaves for one machine at [`ADDRESS`], from the options each run passes.
async fn fake_ssh(machine: Rc<FakeMachine>, calls: Calls, file: String, args: Vec<String>, options: SshRunOptions) -> Result<SshRunResult> {
    assert_eq!(file, "ssh");
    let mut set: HashMap<&str, &str> = HashMap::new();
    for pair in args.windows(2).filter(|pair| pair[0] == "-o") {
        let (name, value) = pair[1].split_once('=').unwrap();
        set.insert(name, value);
    }
    let known_file = set.get("UserKnownHostsFile").map(|file| file.trim_matches('"').to_owned());
    let known_hosts = match &known_file {
        Some(file) => Some(fs::read_file_to_string(file).await.unwrap_or_default()),
        None => None,
    };
    calls.borrow_mut().push(Call { args: args.clone(), input: options.input.clone(), known_hosts: known_hosts.clone() });
    let last = args.last().unwrap().as_str();
    if args[0] == "-G" {
        let answer = machine.aliases.get(last).cloned();
        return Ok(ok(&answer.unwrap_or_else(|| format!("host {ADDRESS}\nuser {}\n{}\nport 22\n", machine.config_user, machine.config_route))));
    }
    let strict = set.get("StrictHostKeyChecking").copied();
    if strict == Some("accept-new") {
        fs::write_file(&known_file.unwrap(), format!("{}\n", host_line())).await?;
        return Ok(ran(255, &format!("jasper@{ADDRESS}: Permission denied (publickey).\r\n")));
    }
    assert_eq!(strict, Some("yes"), "every run that logs in checks the host key strictly");
    let known = match &known_hosts {
        None => machine.known,
        Some(text) if text.contains(&host_line()) => Known::Same,
        Some(text) if !text.trim().is_empty() => Known::Changed,
        Some(_) => Known::Unknown,
    };
    match known {
        Known::Unknown => {
            let stderr = format!("No ED25519 host key is known for {ADDRESS} and you have requested strict checking.\r\nHost key verification failed.\r\n");
            return Ok(ran(255, &stderr));
        }
        Known::Changed => {
            let stderr = format!(
                "@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\r\nHost key for {ADDRESS} has changed and you have requested strict checking.\r\nHost key verification failed.\r\n"
            );
            return Ok(ran(255, &stderr));
        }
        Known::Same => {}
    }
    Ok(match (machine.windows, last) {
        // cmd.exe: no uname; `echo %OS%` expands.
        (true, "echo %OS%") => ok("Windows_NT\r\n"),
        (true, WINDOWS_PAIRING_COMMAND) | (false, "sh -s") => machine.bootstrap.clone(),
        (true, command) => {
            ran(1, &format!("\"{}\" no se reconoce como un comando interno o externo,\r\n", command.split(' ').next().unwrap()))
        }
        (false, "uname -s") => ok("Linux\n"),
        (false, command) => panic!("unexpected remote command {command}"),
    })
}

fn target() -> MachineTarget {
    MachineTarget {
        machine_id: "ts:nJasper".into(),
        name: "jasper".into(),
        dns_name: None,
        tailnet_ips: vec![ADDRESS.into()],
        os: MachineOs::Linux,
        box_id: None,
        ssh: logged_in_as("jasper"),
    }
}
fn logged_in_as(user: &str) -> orq_api_5::api_pkg::MachineSshOverrides {
    orq_api_5::api_pkg::MachineSshOverrides { user: Some(Some(user.into())), ..Default::default() }
}
fn mini_pc() -> MachineTarget {
    MachineTarget {
        machine_id: "ts:nMiniPc".into(),
        name: "minipc".into(),
        os: MachineOs::Windows,
        ssh: logged_in_as("user"),
        ..target()
    }
}

#[derive(Default)]
struct FakeByo {
    added: RefCell<Vec<ByoSshPairingRequest>>,
    removed: RefCell<Vec<String>>,
}
#[async_trait(?Send)]
impl ByoSshMachines for FakeByo {
    async fn add_for_ssh(&self, request: ByoSshPairingRequest) -> Result<ByoSshPairing> {
        self.added.borrow_mut().push(request);
        Ok(ByoSshPairing { box_id: "box-abc123456".into(), script: script() })
    }
    async fn remove(&self, box_id: &str) -> Result<orq_api_5::api_pkg::RemoveByoMachineResponse> {
        self.removed.borrow_mut().push(box_id.to_owned());
        Ok(json_as(json!({ "uninstalled": false })))
    }
}
fn json_as<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> T {
    rt::json::from_value(value).unwrap()
}

struct Setup {
    pairing: Rc<dyn MachinePairingPort>,
    calls: Calls,
    byo: Rc<FakeByo>,
    events: Rc<RefCell<Vec<String>>>,
    dir: TempDir,
}
impl Setup {
    async fn pair(&self, target: MachineTarget, request: PairMachineOverSshRequest) -> PairMachineOverSshResponse {
        self.pairing.pair_over_ssh(target, request).await.unwrap()
    }
    /// The run of `command`.
    fn call(&self, command: &str) -> Call {
        self.calls.borrow().iter().find(|call| call.command() == command).cloned().unwrap()
    }
    fn ran(&self, arg: &str) -> bool {
        self.calls.borrow().iter().any(|call| call.has(arg))
    }
    fn assert_no_secret_in_argv(&self) {
        for call in self.calls.borrow().iter() {
            assert!(!call.args.iter().any(|arg| arg.contains("TOKEN")), "no secret in argv: {}", call.args.join(" "));
        }
    }
}

fn setup(machine: FakeMachine, serving: bool) -> Setup {
    let dir = temp_dir("orq-pairing-test-");
    let calls = Calls::default();
    let byo = Rc::new(FakeByo::default());
    let events: Rc<RefCell<Vec<String>>> = Rc::default();
    let temp = dir.join("tmp");
    fs::sync::mkdir(&temp, Default::default()).unwrap();
    let (machine, ran) = (Rc::new(machine), calls.clone());
    let (linked, runs) = (events.clone(), calls.clone());
    let pairing = create_machine_pairing(MachinePairingDeps {
        byo: byo.clone(),
        byo_route: Rc::new(|| Ok(PairingRoute { mode: BoxConnectionMode::PublicUrl, daemon_url: "https://orq.example.com".into() })),
        local_tailscale: Some(Rc::new(move || {
            Box::pin(async move {
                json_as(json!({
                    "installed": true,
                    "running": true,
                    "dnsName": "orq-host.tail1234.ts.net",
                    "tailnetIp": "100.64.0.1",
                    "servePort": 10000,
                    "serving": serving,
                    "suggestedUrl": "https://orq-host.tail1234.ts.net:10000",
                    "serveCommand": null
                }))
            })
        })),
        summarize: Rc::new(|machine_id| {
            Ok(json_as(json!({
                "id": machine_id,
                "name": "jasper",
                "hostname": null,
                "dnsName": null,
                "os": "linux",
                "tailnetIps": [],
                "online": true,
                "lastSeenAt": null,
                "state": "pairing",
                "visibility": "hidden",
                "capabilities": { "devices": false, "commands": false, "chats": false },
                "boxId": null,
                "wake": { "canWake": false },
                "sudo": {},
                "problems": []
            })))
        }),
        link_box: Some(Rc::new(move |machine_id, box_id| {
            linked.borrow_mut().push(format!("link {machine_id} {box_id} after {} runs", runs.borrow().len()));
            Box::pin(async { Ok(()) })
        })),
        home: Some(dir.join("home")),
        local_user: Some("orquester".into()),
        ssh_binary: None,
        run: Some(Rc::new(move |file, args, options| Box::pin(fake_ssh(machine.clone(), ran.clone(), file, args, options)))),
        temp_dir: Some(temp),
        logger: silent(),
    });
    Setup { pairing, calls, byo, events, dir }
}

fn is_pairing(answer: &PairMachineOverSshResponse) -> bool {
    matches!(answer, PairMachineOverSshResponse::Pairing { .. })
}
fn problem(answer: PairMachineOverSshResponse) -> MachineProblem {
    match answer {
        PairMachineOverSshResponse::Failed { problem } => problem,
        answer => panic!("{answer:?}"),
    }
}
fn accepting(fingerprint: &str) -> PairMachineOverSshRequest {
    PairMachineOverSshRequest { accept_host_key_fingerprint: Some(fingerprint.into()), ..Default::default() }
}

/// a tailnet peer's unknown host key is pinned without asking: Tailscale already authenticated the machine
#[rt::test]
async fn a_tailnet_peers_unknown_host_key_is_pinned() {
    let t = setup(FakeMachine::default(), false);
    assert!(is_pairing(&t.pair(target(), Default::default()).await));
    assert_eq!(t.byo.added.borrow().len(), 1);
    assert_eq!(t.call("sh -s").known_hosts, Some(format!("{}\n", host_line())), "exactly the offered key is trusted");
}

/// an unknown host key reached through a proxy is shown for confirmation, even at a tailnet address
#[rt::test]
async fn an_unknown_host_key_behind_a_proxy_is_confirmed() {
    let machine = FakeMachine { config_route: format!("hostname {ADDRESS}\nproxyjump bastion.example.com"), ..Default::default() };
    let t = setup(machine, false);
    let answer = t.pair(target(), Default::default()).await;
    assert!(matches!(answer, PairMachineOverSshResponse::ConfirmHostKey { .. }), "{answer:?}");
    assert!(t.byo.added.borrow().is_empty());
}

/// an unknown host key off the tailnet is shown for confirmation first; the confirmed key alone is pinned, and the bootstrap's secret goes over stdin only
#[rt::test]
async fn an_unknown_host_key_off_the_tailnet_is_confirmed_first() {
    let probes = ["orq-probe: sudo=no", "orq-probe: linger=off", "orq-probe: oom.tailscaled=missing", "orq-probe: oom.sshd=ok", "orq-probe: oom.orq-agent=missing"].join("\n");
    let machine = FakeMachine { config_route: "hostname jasper.lan".into(), bootstrap: ran(0, &format!("{probes}\n")), ..Default::default() };
    let t = setup(machine, true);

    let first = t.pair(target(), Default::default()).await;
    let host_key = MachineSshHostKey { key_type: KEY_TYPE.into(), fingerprint: FINGERPRINT.into(), host: ADDRESS.into() };
    assert_eq!(first, PairMachineOverSshResponse::ConfirmHostKey { host_key });
    assert!(t.byo.added.borrow().is_empty(), "nothing is created before the owner confirmed");
    assert!(!t.ran("sh -s"));

    assert!(is_pairing(&t.pair(target(), accepting(FINGERPRINT)).await));
    // A tailnet peer while `tailscale serve` routes to the daemon: its tailnet HTTPS URL.
    {
        let added = t.byo.added.borrow();
        assert_eq!(added.len(), 1);
        assert_eq!((added[0].kind, added[0].name.as_str()), (ByoMachineKind::Linux, "jasper"));
        assert_eq!((added[0].daemon_url.as_str(), added[0].connect_route), ("https://orq-host.tail1234.ts.net:10000", BoxConnectionMode::Tailscale));
    }
    let bootstrap = t.call("sh -s");
    assert_eq!(bootstrap.known_hosts, Some(format!("{}\n", host_line())), "exactly the confirmed key is trusted");
    assert!(bootstrap.has("BatchMode=yes"));
    assert_eq!(bootstrap.input, Some(script()));
    t.assert_no_secret_in_argv();
    let runs = t.calls.borrow().len();
    assert_eq!(*t.events.borrow(), [format!("link ts:nJasper box-abc123456 after {} runs", runs - 1)], "the record is linked before the bootstrap runs");
    assert!(fs::readdir(&t.dir.join("tmp")).await.unwrap().is_empty(), "the throwaway known_hosts files are gone");

    let probe = t.pairing.last_probe("ts:nJasper").unwrap();
    assert_eq!(probe.sudo.passwordless, Some(false));
    use MachineProblemCode::{LingerOff, OomProtectionMissing, SudoUnavailable};
    assert_eq!(probe.problems.iter().map(|problem| problem.code).collect::<Vec<_>>(), [SudoUnavailable, LingerOff, OomProtectionMissing]);
    assert!(probe.problems[1].fix.as_ref().unwrap().contains("sudo loginctl enable-linger jasper"));
    assert!(probe.problems[2].message.starts_with("tailscaled, orq-agent on jasper aren't protected"));
    assert_eq!(t.pairing.last_probe("ts:other"), None);
}

/// a changed host key blocks pairing, and so does a key that is no longer the confirmed one
#[rt::test]
async fn a_changed_host_key_blocks_pairing() {
    let changed = setup(FakeMachine { known: Known::Changed, ..Default::default() }, false);
    let blocked = problem(changed.pair(target(), Default::default()).await);
    assert_eq!(blocked.code, MachineProblemCode::SshHostKeyChanged);
    assert!(changed.byo.added.borrow().is_empty());
    assert!(!changed.ran("StrictHostKeyChecking=accept-new"), "a changed key is never fetched to be offered again");

    let swapped = setup(FakeMachine::default(), false);
    let result = problem(swapped.pair(target(), accepting("SHA256:theOneTheOwnerSawBefore0000000000000000000")).await);
    assert_eq!(result.code, MachineProblemCode::SshHostKeyChanged);
    assert!(swapped.byo.added.borrow().is_empty());
}

/// a known host goes straight to the bootstrap; when it fails its record is removed and the script's own error is named
#[rt::test]
async fn a_failed_bootstrap_removes_its_record_and_names_the_error() {
    let stderr = "orq-bootstrap: downloading orq-agent (linux-x64)\norq-bootstrap: error: could not download orq-agent (linux-x64) (last HTTP status 000)\n";
    let t = setup(FakeMachine { known: Known::Same, bootstrap: ran(1, stderr), ..Default::default() }, false);
    let problem = problem(t.pair(target(), Default::default()).await);
    assert_eq!(problem.code, MachineProblemCode::PairBootstrapFailed);
    assert_eq!(problem.message, "Pairing jasper failed: could not download orq-agent (linux-x64) (last HTTP status 000).");
    assert!(!t.ran("StrictHostKeyChecking=accept-new"));
    // Not serving over the tailnet: the configured route.
    assert_eq!(t.byo.added.borrow()[0].daemon_url, "https://orq.example.com");
    assert_eq!(*t.byo.removed.borrow(), ["box-abc123456"]);
    assert_eq!(t.pairing.last_probe("ts:nJasper"), None, "no probe line, no probe");
}

/// with no user given or configured, the owner is asked for one instead of this server's own user name being guessed
#[rt::test]
async fn with_no_user_the_owner_is_asked_for_one() {
    let nobody = || MachineTarget { ssh: Default::default(), ..target() };
    let t = setup(FakeMachine { known: Known::Same, ..Default::default() }, false);
    let problem = problem(t.pair(nobody(), Default::default()).await);
    assert_eq!(problem.code, MachineProblemCode::SshAuthRefused);
    assert!(problem.message.contains("which user to log in to jasper as"));
    assert_eq!(t.calls.borrow().iter().map(|call| call.args[0].clone()).collect::<Vec<_>>(), ["-G"], "nothing but the config lookup ran");

    // ~/.ssh/config naming a user for that host is the owner's choice.
    let configured = setup(FakeMachine { known: Known::Same, config_user: "jasper", ..Default::default() }, false);
    assert!(is_pairing(&configured.pair(nobody(), Default::default()).await));
}

/// with no alias given, the ~/.ssh/config Host that reaches the machine's tailnet IP is used, with its user
#[rt::test]
async fn the_config_host_that_reaches_the_tailnet_ip_is_used() {
    let aliases = HashMap::from([
        ("other", "host other\nuser root\nhostname 10.0.0.5\nport 22\n".to_owned()),
        ("minipc", format!("host minipc\nuser user\nhostname {ADDRESS}\nport 22\n")),
    ]);
    let t = setup(FakeMachine { known: Known::Same, aliases, ..Default::default() }, false);
    t.dir.write(
        "home/.ssh/config",
        format!("Host other\n  HostName 10.0.0.5\n\nHost *.example\n  User nobody\n\n# Mini PC\nHost minipc\n  HostName {ADDRESS}\n  User user\n"),
    );
    assert!(is_pairing(&t.pair(MachineTarget { ssh: Default::default(), ..target() }, Default::default()).await));
    let bootstrap = t.call("sh -s");
    assert_eq!(bootstrap.args[bootstrap.args.len() - 2], "minipc");
    assert!(!bootstrap.has("-l"), "the alias's own user, not a guessed one");
}

/// a Windows machine is confirmed by cmd.exe and paired by PowerShell reading the script on stdin; its probe reads like the real mini PC's
#[rt::test]
async fn a_windows_machine_is_paired_by_powershell() {
    let observed = fixture("machines/fixtures/windows-pairing-probe.stderr.txt");
    let t = setup(FakeMachine { known: Known::Same, windows: true, bootstrap: ran(0, &observed), ..Default::default() }, false);
    assert!(is_pairing(&t.pair(mini_pc(), Default::default()).await));
    let commands: Vec<String> = t.calls.borrow().iter().skip(1).map(|call| call.command().to_owned()).collect();
    assert_eq!(commands, ["echo %OS%", WINDOWS_PAIRING_COMMAND]);
    assert_eq!(t.byo.added.borrow()[0].kind, ByoMachineKind::Windows);
    assert_eq!(t.calls.borrow().last().unwrap().input, Some(script()));
    t.assert_no_secret_in_argv();
    let probe = t.pairing.last_probe("ts:nMiniPc").unwrap();
    // An administrator over SSH is elevated without a prompt: Windows' passwordless sudo.
    assert_eq!(probe.sudo.passwordless, Some(true));
    assert!(probe.problems.is_empty(), "{:?}", probe.problems);
}

/// a ~/.ssh/config user Orquester wouldn't accept typed is still the one the problems name
#[rt::test]
async fn a_config_user_not_accepted_typed_is_named_in_problems() {
    for user in ["CORP\\bob", "John Doe"] {
        let aliases = HashMap::from([("minipc", format!("host minipc\nuser {user}\nhostname {ADDRESS}\nport 22\n"))]);
        let run_with = |bootstrap| {
            let t = setup(FakeMachine { known: Known::Same, windows: true, aliases: aliases.clone(), bootstrap, ..Default::default() }, false);
            t.dir.write("home/.ssh/config", "Host minipc\n");
            t
        };
        let nobody = || MachineTarget { ssh: Default::default(), ..mini_pc() };
        let t = run_with(ran(0, "orq-probe: autologon=off\r\n"));
        assert!(is_pairing(&t.pair(nobody(), Default::default()).await));
        let probe = t.pairing.last_probe("ts:nMiniPc").unwrap();
        let fix = probe.problems[0].fix.as_ref().unwrap();
        assert!(fix.starts_with(&format!("Turn on automatic sign-in for {user} on minipc")), "{fix}");

        // A command to paste leaves such a user to ~/.ssh/config: a shell would drop its backslash or split it.
        let refused = run_with(ran(255, "Permission denied (publickey).\r\n"));
        let fix = problem(refused.pair(nobody(), Default::default()).await).fix.unwrap();
        assert!(re!(r"`ssh-copy-id -i \S+ minipc`").test(&fix), "{fix}");
    }
}

/// the commands to run on a Linux machine quote a domain account
#[rt::test]
async fn commands_to_run_on_a_linux_machine_quote_a_domain_account() {
    let bootstrap = ran(0, "orq-probe: linger=off\norq-probe: kvm=missing:kvm\n");
    let t = setup(FakeMachine { known: Known::Same, config_user: "CORP\\bob", bootstrap, ..Default::default() }, false);
    assert!(is_pairing(&t.pair(MachineTarget { ssh: Default::default(), ..target() }, Default::default()).await));
    let fixes: Vec<_> = t.pairing.last_probe("ts:nJasper").unwrap().problems.into_iter().filter_map(|problem| problem.fix).collect();
    assert_eq!(fixes, [r"On jasper: sudo loginctl enable-linger 'CORP\bob'", r"On jasper: sudo usermod -aG kvm 'CORP\bob', then restart jasper."]);
}

/// Windows gaps are named with their fixes, and a non-administrator is refused naming the account
#[rt::test]
async fn windows_gaps_are_named_and_a_non_administrator_is_refused() {
    let gaps = ["orq-probe: sudo=yes", "orq-probe: whpx=off", "orq-probe: autologon=off", "orq-probe: desktop=none", "orq-probe: desktop-helper=installed"].join("\r\n");
    let bootstrap = ran(0, &format!("{gaps}\r\n"));
    let machine = setup(FakeMachine { known: Known::Same, windows: true, bootstrap, ..Default::default() }, false);
    assert!(is_pairing(&machine.pair(mini_pc(), Default::default()).await));
    let problems = machine.pairing.last_probe("ts:nMiniPc").unwrap().problems;
    assert_eq!(
        problems.iter().map(|problem| problem.code).collect::<Vec<_>>(),
        [MachineProblemCode::WhpxOff, MachineProblemCode::NoDesktopSession]
    );
    assert!(problems[0].fix.as_ref().unwrap().contains("Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform"));
    assert!(re!(r"Autologon.*DefaultUserName=user under HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon\.", "s").test(problems[1].fix.as_ref().unwrap()));
    let text = rt::json::stringify(&problems);
    assert!(!re!(r"password=|DefaultPassword", "i").test(&text), "no fix asks to store a password in the registry");

    let stderr = "orq-probe: sudo=no\r\norq-bootstrap: error: run the pairing command in PowerShell as Administrator: orq-agent installs a Windows service\r\n";
    let refused = setup(FakeMachine { known: Known::Same, windows: true, bootstrap: ran(1, stderr), ..Default::default() }, false);
    let problem = problem(refused.pair(mini_pc(), Default::default()).await);
    assert_eq!(problem.code, MachineProblemCode::SudoUnavailable);
    assert!(problem.message.starts_with("user isn't an administrator on minipc"));
    assert_eq!(*refused.byo.removed.borrow(), ["box-abc123456"], "the failed pairing's record is removed");
}
