//! Port of apps/daemon/src/devices/hosts/vphone/readiness.ts: what a Mac needs before it can run vphone research VMs, probed over the box
//! link (the checks mirror vphone-ws's `HostReadiness` and vphone-cli's host-setup guide). Each check that fails says in plain English what
//! is wrong and gives the exact command that fixes it; Orquester never changes SIP, AMFI or boot-args itself. Only the template can be built
//! for the owner (the `vphone-template` setup action), from the IPSWs set in Settings, when the agent may use sudo.
//!
//! The evaluators are pure (tested against captured command outputs); [`probe_vphone_host`] gathers those outputs.
use super::cli::{RunOptions, VPHONE_BASE_MACHINE, VphoneBoxLink, VphoneCli, VphoneCliLocation, VphoneMachine, VphoneTemplate, last_line, run_in_box};
use indexmap::IndexSet;
use orq_api_5::api_pkg::{DeviceReadinessCheck, DeviceReadinessState};
use rt::abort::AbortSignal;
use rt::promise::all_settled;
use rt::str16;
use std::collections::HashSet;
use std::rc::Rc;

/// The setup action that builds the template.
pub const VPHONE_TEMPLATE_ACTION: &str = "vphone-template";

/// Where vphone-cli may be (besides `$VPHONE_CLI_PATH` and PATH).
const VPHONE_CLI_CANDIDATES: &[&str] = &["/opt/homebrew/bin/vphone-cli", "/usr/local/bin/vphone-cli"];
const VPHONE_LAUNCHPAD_CANDIDATES: &[&str] = &[
    "/opt/homebrew/bin/vphone-launchpad-cli",
    "/usr/local/bin/vphone-launchpad-cli",
    "/Applications/vphone-launchpad.app/Contents/MacOS/vphone-launchpad-cli",
];

/// `vphone-cli host preflight`'s outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VphonePreflight {
    pub exit_code: i64,
    pub last_line: String,
}

/// Everything the checks read, as captured from the Mac.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VphoneProbe {
    /// vphone-cli (or vphone-launchpad-cli) as found; `None`: neither.
    pub cli: Option<VphoneCliLocation>,
    /// `sw_vers -productVersion`.
    pub macos_version: String,
    /// `sysctl -n kern.hv_vmm_present`.
    pub hv_vmm_present: String,
    /// `csrutil allow-research-guests status`.
    pub research_guests: String,
    /// `nvram boot-args`.
    pub boot_args: String,
    /// `ps -ax -o command=`.
    pub processes: String,
    /// `None` when not run.
    pub preflight: Option<VphonePreflight>,
    pub templates: Vec<VphoneTemplate>,
    pub machines: Vec<VphoneMachine>,
}

/// What the checks read besides the probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VphoneReadinessContext {
    /// Both IPSW sources are set for this machine in Settings.
    pub sources_set: bool,
    /// The box agent runs as root or has passwordless sudo (building a template needs root).
    pub can_elevate: bool,
}

/// What a lease's machine is cloned from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VphoneCloneSource {
    Template { id: String, summary: String },
    Machine { name: String },
}

/// A usable (current) template, else the base machine to `vm clone`.
pub fn choose_clone_source(templates: &[VphoneTemplate], machines: &[VphoneMachine]) -> Option<VphoneCloneSource> {
    if let Some(template) = templates.iter().find(|template| !template.stale) {
        return Some(VphoneCloneSource::Template { id: template.id.clone(), summary: template.summary.clone() });
    }
    let base = machines.iter().any(|machine| machine.name == VPHONE_BASE_MACHINE);
    base.then(|| VphoneCloneSource::Machine { name: VPHONE_BASE_MACHINE.to_owned() })
}

fn check(id: &str, label: &str, state: DeviceReadinessState, detail: impl Into<String>) -> DeviceReadinessCheck {
    DeviceReadinessCheck { id: id.to_owned(), label: label.to_owned(), state, detail: Some(detail.into()), fix_action_id: None }
}

/// Pick vphone-cli: `$VPHONE_CLI_PATH`, PATH, the Homebrew prefixes; else vphone-launchpad-cli (`exec`).
fn locate_vphone_cli(env_path: Option<&str>, which_cli: Option<&str>, which_launchpad: Option<&str>, executable: &HashSet<String>) -> Option<VphoneCliLocation> {
    let first = |named: &[Option<&str>], candidates: &[&str]| {
        let mut paths = named.iter().copied().flatten().chain(candidates.iter().copied());
        paths.find(|path| !path.is_empty() && executable.contains(*path)).map(str::to_owned)
    };
    if let Some(command) = first(&[env_path, which_cli], VPHONE_CLI_CANDIDATES) {
        return Some(VphoneCliLocation { command, prefix: Vec::new() });
    }
    let command = first(&[which_launchpad], VPHONE_LAUNCHPAD_CANDIDATES)?;
    Some(VphoneCliLocation { command, prefix: vec!["exec".to_owned()] })
}

fn check_cli(cli: Option<&VphoneCliLocation>) -> DeviceReadinessCheck {
    let Some(cli) = cli else {
        return check(
            "vphone-cli",
            "vphone-cli",
            DeviceReadinessState::Missing,
            "vphone-cli is not on PATH, in /opt/homebrew/bin or /usr/local/bin, or at $VPHONE_CLI_PATH. Install vphone Launchpad, then run: \
             ln -s /Applications/vphone-launchpad.app/Contents/MacOS/vphone-launchpad-cli /opt/homebrew/bin/ \
             (or set VPHONE_CLI_PATH to vphone-cli's full path for the Orquester agent).",
        );
    };
    let detail = if cli.prefix.is_empty() { cli.command.clone() } else { format!("{} (through Launchpad)", cli.command) };
    check("vphone-cli", "vphone-cli", DeviceReadinessState::Ok, detail)
}

fn check_macos(version: &str) -> DeviceReadinessCheck {
    let version = str16::trim(version);
    let major = rt::num::parse_int(version.split('.').next().unwrap_or_default(), 10);
    let (state, detail) = if !major.is_finite() {
        let unread = "Could not read the macOS version (sw_vers -productVersion). Research iPhones need an Apple Silicon Mac on macOS 15 or newer.";
        (DeviceReadinessState::Missing, unread.to_owned())
    } else if major >= 15.0 {
        (DeviceReadinessState::Ok, format!("macOS {version}"))
    } else {
        let update = format!("This Mac runs macOS {version}. Update to macOS 15 or newer in System Settings → General → Software Update.");
        (DeviceReadinessState::Error, update)
    };
    check("macos", "macOS 15 or newer", state, detail)
}

fn check_not_vm(hv_vmm_present: &str) -> DeviceReadinessCheck {
    let (state, detail) = match str16::trim(hv_vmm_present) {
        "0" => (DeviceReadinessState::Ok, "kern.hv_vmm_present = 0"),
        "1" => (
            DeviceReadinessState::Error,
            "This Mac is itself a virtual machine (kern.hv_vmm_present = 1): research iPhones cannot boot nested. Use a physical Apple Silicon Mac.",
        ),
        _ => (
            DeviceReadinessState::Error,
            "Could not tell whether this Mac is a virtual machine (sysctl -n kern.hv_vmm_present gave no answer). Research iPhones need a physical Apple Silicon Mac.",
        ),
    };
    check("not-vm", "A physical Mac (not a VM)", state, detail)
}

/// `csrutil allow-research-guests status` → "Allow Research Guests status: enabled." / "…: disabled."
fn check_research_guests(csrutil_output: &str) -> DeviceReadinessCheck {
    let enabled = rt::re!(r":\s*enabled\b", "i").test(csrutil_output) && !rt::re!(r":\s*disabled\b", "i").test(csrutil_output);
    let (state, detail) = if enabled {
        (DeviceReadinessState::Ok, "csrutil allow-research-guests: enabled")
    } else {
        (
            DeviceReadinessState::Missing,
            "macOS does not allow research guests, so vphone VMs won't boot. Restart into macOS Recovery, open Terminal and run: \
             csrutil allow-research-guests enable — then restart. Orquester never changes this for you.",
        )
    };
    check("research-guests", "Research guests allowed", state, detail)
}

/// True when `boot-args` carries `key=<v>` with a nonzero value.
fn boot_arg_is_set(boot_args: &str, key: &str) -> bool {
    let value = rt::re!(r"[\s\t\n]+").split(boot_args).into_iter().find_map(|token| token.strip_prefix(key)?.strip_prefix('='));
    value.is_some_and(|value| !matches!(value, "" | "0" | "0x0"))
}

/// The bundle a vphone-cli path sits in (`…/VPhone.bundle`), for the escalator command.
fn bundle_of(cli: Option<&VphoneCliLocation>) -> Option<&str> {
    Some(rt::re!(r"^(.*)\/Contents\/MacOS\/vphone-cli$").exec(&cli?.command)?.str(1))
}

fn check_amfi(probe: &VphoneProbe) -> DeviceReadinessCheck {
    let amfidont = probe.processes.split('\n').any(|line| line.contains("amfidont") && !line.contains("vphone-amfidont"));
    let boot_arg = boot_arg_is_set(&probe.boot_args, "amfi_get_out_of_my_way");
    let label = "AMFI lets vphone-vm run";
    if probe.preflight.as_ref().is_some_and(|preflight| preflight.exit_code == 0) {
        return check("amfi", label, DeviceReadinessState::Ok, "vphone-cli host preflight passed");
    }
    if probe.preflight.is_none() && (boot_arg || amfidont) {
        let detail = if boot_arg { "amfi_get_out_of_my_way=1 is in boot-args" } else { "amfidont is running" };
        return check("amfi", label, DeviceReadinessState::Ok, detail);
    }
    let bundle = bundle_of(probe.cli.as_ref()).unwrap_or("/path/to/VPhone.bundle");
    let note = probe.preflight.as_ref().map(|preflight| format!(" (vphone-cli host preflight: {})", preflight.last_line)).unwrap_or_default();
    let state = if probe.preflight.is_some() { DeviceReadinessState::Error } else { DeviceReadinessState::Missing };
    let detail = format!(
        "AMFI will stop the signed vphone-vm{note}. Pick one: start amfidont; or, with SIP debugging relaxed \
         (Recovery: csrutil enable --without debug), run: sudo \"{bundle}/Contents/MacOS/vphone-escalator\" allow \"{bundle}/Contents/MacOS/vphone-vm\"; \
         or (Recovery: csrutil disable) add the boot-arg — review the current boot-args first — with: sudo nvram boot-args=\"amfi_get_out_of_my_way=1\" and restart. \
         Orquester never changes SIP or AMFI for you."
    );
    check("amfi", label, state, detail)
}

fn check_template(probe: &VphoneProbe, context: VphoneReadinessContext) -> DeviceReadinessCheck {
    let label = "A vphone template to clone";
    if let Some(source) = choose_clone_source(&probe.templates, &probe.machines) {
        let detail = match source {
            VphoneCloneSource::Template { id, summary } => format!("Template {id} ({summary})"),
            VphoneCloneSource::Machine { name } => format!("Base machine {name}"),
        };
        return check("template", label, DeviceReadinessState::Ok, detail);
    }
    let stale = if probe.templates.is_empty() { "" } else { " The templates on this Mac are stale (built by another vphone-cli series)." };
    if context.sources_set && context.can_elevate && probe.cli.is_some() {
        let detail = format!(
            "No template yet.{stale} Orquester can build one from the IPSWs set for this machine (about an hour; it runs vphone-cli with sudo)."
        );
        let missing = check("template", label, DeviceReadinessState::Missing, detail);
        return DeviceReadinessCheck { fix_action_id: Some(VPHONE_TEMPLATE_ACTION.to_owned()), ..missing };
    }
    let why = if context.sources_set && !context.can_elevate {
        " Building one needs root, and the Orquester agent on this Mac has no passwordless sudo, so run it yourself:"
    } else {
        " On the Mac run:"
    };
    let settings = if context.sources_set { "" } else { " — or set both IPSW sources for this machine in Settings → Devices and let Orquester build it." };
    let detail = format!(
        "No vphone template yet.{stale}{why} sudo vphone-cli vm create {VPHONE_BASE_MACHINE} --iphone-source <iPhone17,3 restore IPSW> --cloudos-source <cloudOS IPSW> --skip-first-boot{settings}"
    );
    check("template", label, DeviceReadinessState::Missing, detail)
}

/// Every check, in display order.
pub fn evaluate_vphone_readiness(probe: &VphoneProbe, context: VphoneReadinessContext) -> Vec<DeviceReadinessCheck> {
    vec![
        check_cli(probe.cli.as_ref()),
        check_macos(&probe.macos_version),
        check_not_vm(&probe.hv_vmm_present),
        check_research_guests(&probe.research_guests),
        check_amfi(probe),
        check_template(probe, context),
    ]
}

/// One probe command's outcome.
#[derive(Clone)]
struct Output {
    exit_code: i64,
    text: String,
}
impl Output {
    /// The first output line of a command that succeeded, unless it is blank.
    fn first_line(&self) -> Option<&str> {
        let line = str16::trim(self.text.split('\n').next().unwrap_or_default());
        (self.exit_code == 0 && !line.is_empty()).then_some(line)
    }
    /// The output of a command that succeeded, else nothing.
    fn text(&self) -> String {
        if self.exit_code == 0 { self.text.clone() } else { String::new() }
    }
}

async fn run_probe(link: Rc<VphoneBoxLink>, signal: Option<AbortSignal>, command: &'static str, args: Vec<String>) -> Output {
    match run_in_box(&*link, command, &args, RunOptions { signal, timeout_ms: Some(20_000), ..Default::default() }).await {
        Ok(result) => {
            let stderr = if result.stderr.is_empty() { String::new() } else { format!("\n{}", result.stderr) };
            Output { exit_code: result.exit_code, text: str16::trim(&format!("{}{stderr}", result.stdout)).to_owned() }
        }
        Err(_) => Output { exit_code: -1, text: String::new() },
    }
}

/// Gather the probe's outputs from the Mac (each command on its own, no shell; failures read as empty).
pub async fn probe_vphone_host(link: Rc<VphoneBoxLink>, signal: Option<&AbortSignal>) -> VphoneProbe {
    let commands: [(&str, &[&str]); 8] = [
        ("/usr/bin/printenv", &["VPHONE_CLI_PATH"]),
        ("/usr/bin/which", &["vphone-cli"]),
        ("/usr/bin/which", &["vphone-launchpad-cli"]),
        ("/usr/bin/sw_vers", &["-productVersion"]),
        ("/usr/sbin/sysctl", &["-n", "kern.hv_vmm_present"]),
        ("/usr/bin/csrutil", &["allow-research-guests", "status"]),
        ("/usr/sbin/nvram", &["boot-args"]),
        ("/bin/ps", &["-ax", "-o", "command="]),
    ];
    let run = |command: &'static str, args: &[&str]| run_probe(link.clone(), signal.cloned(), command, args.iter().map(|arg| (*arg).to_owned()).collect());
    let answers = all_settled(commands.map(|(command, args)| run(command, args))).await;
    let [env_path, which_cli, which_launchpad, macos, hv, research, boot_args, processes] = &answers[..] else { return VphoneProbe::default() };
    let named = [env_path.first_line(), which_cli.first_line(), which_launchpad.first_line()];
    let candidates: IndexSet<&str> =
        named.into_iter().flatten().chain(VPHONE_CLI_CANDIDATES.iter().copied()).chain(VPHONE_LAUNCHPAD_CANDIDATES.iter().copied()).collect();
    let tested = all_settled(candidates.iter().map(|path| run("/bin/test", &["-x", path]))).await;
    let executable = candidates.iter().zip(tested).filter(|(_, tested)| tested.exit_code == 0).map(|(path, _)| (*path).to_owned()).collect();
    let cli = locate_vphone_cli(named[0], named[1], named[2], &executable);

    let (mut preflight, mut templates, mut machines) = (None, Vec::new(), Vec::new());
    if let Some(cli) = &cli {
        let vphone = VphoneCli::new(link.clone(), cli.clone());
        let checked = vphone.preflight(signal);
        let (lister, stop) = (vphone.clone(), signal.cloned());
        let found_templates = rt::spawn(async move { lister.list_templates(stop.as_ref()).await });
        let (lister, stop) = (vphone, signal.cloned());
        let found_machines = rt::spawn(async move { lister.list_machines(stop.as_ref()).await });
        preflight = checked.await.ok().map(|checked| VphonePreflight { exit_code: checked.exit_code, last_line: last_line(&checked) });
        templates = found_templates.await.unwrap_or_default();
        machines = found_machines.await.unwrap_or_default();
    }
    VphoneProbe {
        cli,
        macos_version: macos.text(),
        hv_vmm_present: hv.text(),
        research_guests: research.text.clone(),
        boot_args: boot_args.text(),
        processes: processes.text.clone(),
        preflight,
        templates,
        machines,
    }
}

#[cfg(test)]
#[path = "readiness_test.rs"]
mod readiness_test;
