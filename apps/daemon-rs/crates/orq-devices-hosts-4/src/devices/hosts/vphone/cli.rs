//! Port of apps/daemon/src/devices/hosts/vphone/cli.ts: `vphone-cli` on a bring-your-own Mac, over the box link (`BoxConnection::exec`,
//! never a shell, never SSH). Only the commands the research host needs, with their `--json` outputs parsed tolerantly (the CLI is
//! third-party and drifts):
//!
//! - `vm list --json` → `[{name, restoreInfo: {ios: {version, build}}, template, udid, …}]`
//! - `vm template list --json` → `{templates: [{id, stale, key: {summary}, machines}], building, damaged}`
//! - `vm create <name> --template <id> --skip-first-boot`: a clone of a frozen template with a new identity (`vm clone` cannot reach
//!   templates: they live outside the machine names)
//! - `vm clone <base> <name> --new-identity`: a clone of a stopped base machine
//! - `vm launch <name> --headless --api-listen 127.0.0.1:0`: detached; `VPHONE_API_TOKEN` in its env
//! - `vm stop <name>`, `vm delete <name> --force`, `host preflight`
//! - `vm create <name> --iphone-source … --cloudos-source … --skip-first-boot`: builds the template (needs root), with `=== Stage ===`
//!   banners on its output
//!
//! When only `vphone-launchpad-cli` is installed, every command runs as `vphone-launchpad-cli exec …`.
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_devices_1::devices::host::DeviceCommandResult;
use rt::Promise;
use rt::abort::AbortSignal;
use rt::json::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// TS picks what the module uses of the connection (here `exec`; the host adds `box_id`, `sys`, `connected`, `forward_to_host`, `request`,
/// `detached_procs` and `on_status`).
pub type VphoneBoxLink = dyn BoxConnection;

/// How to run vphone-cli on the Mac.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VphoneCliLocation {
    /// The executable.
    pub command: String,
    /// Arguments before vphone-cli's own (`["exec"]` for vphone-launchpad-cli).
    pub prefix: Vec<String>,
}

/// Options of [`run_in_box`].
#[derive(Clone, Default)]
pub struct RunOptions {
    pub env: Option<IndexMap<String, String>>,
    pub signal: Option<AbortSignal>,
    /// Default 2 minutes ([`VphoneCli`]'s commands have their own).
    pub timeout_ms: Option<i64>,
    /// Each output line (stdout and stderr), as it arrives.
    pub on_line: Option<Rc<dyn Fn(&str)>>,
}

const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

/// Run one program in the box, without a shell; never fails for a nonzero exit. It starts now, awaited or not.
pub fn run_in_box(link: &VphoneBoxLink, command: &str, args: &[String], options: RunOptions) -> Promise<rt::Result<DeviceCommandResult>> {
    todo!()
}

/// Splits byte chunks into lines ([`line_splitter`]).
pub struct LineSplitter {
    on_line: Rc<dyn Fn(&str)>,
    pending: RefCell<String>,
}
impl LineSplitter {
    /// More output: every whole non-blank line in it is handed on.
    pub fn push(&self, chunk: &[u8]) {
        todo!()
    }
    /// The output ended: hand the rest on.
    pub fn flush(&self) {
        todo!()
    }
}

/// Feed byte chunks, get whole lines (without `\r`).
pub fn line_splitter(on_line: Rc<dyn Fn(&str)>) -> LineSplitter {
    LineSplitter { on_line, pending: RefCell::default() }
}

/// A machine in `vm list --json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VphoneMachine {
    pub name: String,
    pub ios_version: Option<String>,
    pub template: Option<String>,
    pub udid: Option<String>,
}

/// A frozen template in `vm template list --json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VphoneTemplate {
    pub id: String,
    pub summary: String,
    pub stale: bool,
}

/// The JSON document in a command's stdout (from the first line that opens one, if notes preceded it); `Null` when there is none.
pub fn parse_json_output(stdout: &str) -> Value {
    todo!()
}

/// One machine of `vm list` or `vm info`; `None` without a name.
pub fn parse_machine(value: &Value) -> Option<VphoneMachine> {
    todo!()
}

/// `vm list --json`'s machines.
pub fn parse_machine_list(stdout: &str) -> Vec<VphoneMachine> {
    todo!()
}

/// `vm template list --json`'s templates.
pub fn parse_template_list(stdout: &str) -> Vec<VphoneTemplate> {
    todo!()
}

/// The address `vm launch --api-listen 127.0.0.1:0` reports: `[api] HTTP/WebSocket API: http://127.0.0.1:8765`.
pub fn parse_api_listen_port(line: &str) -> Option<u16> {
    todo!()
}

/// A stage banner (`=== CFW install (host-mount) ===`), as vphone-cli prints them between the stages of a long command; `None` for any other
/// line. Tolerant of drift: any run of `=` around text.
pub fn parse_stage_banner(line: &str) -> Option<String> {
    todo!()
}

/// One stage of `vm create`.
#[derive(Clone, Copy, Debug)]
pub struct CreateStage {
    /// Whether a banner is this stage's.
    pub banner: fn(&str) -> bool,
    pub label: &'static str,
}

/// The stages `vm create` announces, in order (from vphone-ws's mapping), to turn banners into a percentage.
pub static CREATE_STAGES: &[CreateStage] = &[
    CreateStage { banner: |text| rt::re!("template|find", "i").test(text), label: "Finding a template" },
    CreateStage { banner: |text| rt::re!("prepare", "i").test(text), label: "Preparing firmware" },
    CreateStage { banner: |text| rt::re!("patch", "i").test(text), label: "Patching firmware" },
    CreateStage { banner: |text| rt::re!("restore", "i").test(text), label: "Restoring iOS" },
    CreateStage { banner: |text| rt::re!("cfw|install", "i").test(text), label: "Installing the guest environment" },
    CreateStage { banner: |text| rt::re!("trim|setup|slim", "i").test(text), label: "Setting up the template" },
    CreateStage { banner: |text| rt::re!("first boot|boot", "i").test(text), label: "First boot" },
];

/// A banner's stage index in [`CREATE_STAGES`], or `None` (TS -1) for one this build does not know.
pub fn create_stage_index(banner: &str) -> Option<usize> {
    CREATE_STAGES.iter().position(|stage| (stage.banner)(banner))
}

/// A command and its arguments ([`VphoneCli::argv`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VphoneArgv {
    pub command: String,
    pub args: Vec<String>,
}

/// vphone-cli, with the box link and where it lives. Cheap to clone. The methods that answer a `Promise` start their command now.
#[derive(Clone)]
pub struct VphoneCli {
    link: Rc<VphoneBoxLink>,
    pub location: VphoneCliLocation,
}
impl VphoneCli {
    pub fn new(link: Rc<VphoneBoxLink>, location: VphoneCliLocation) -> Self {
        Self { link, location }
    }

    /// `vphone-cli <args>`.
    pub fn run(&self, args: &[String], options: RunOptions) -> Promise<rt::Result<DeviceCommandResult>> {
        let VphoneArgv { command, args } = self.argv(args);
        run_in_box(&*self.link, &command, &args, options)
    }

    /// The argv of a command (for detached launches).
    pub fn argv(&self, args: &[String]) -> VphoneArgv {
        VphoneArgv { command: self.location.command.clone(), args: [self.location.prefix.as_slice(), args].concat() }
    }

    /// Every machine; fails when the CLI does.
    pub async fn list_machines(&self, signal: Option<&AbortSignal>) -> rt::Result<Vec<VphoneMachine>> {
        todo!()
    }

    /// One machine; `None` when the CLI knows none.
    pub async fn machine_info(&self, name: &str, signal: Option<&AbortSignal>) -> rt::Result<Option<VphoneMachine>> {
        todo!()
    }

    /// Every template; empty when the CLI fails.
    pub async fn list_templates(&self, signal: Option<&AbortSignal>) -> rt::Result<Vec<VphoneTemplate>> {
        todo!()
    }

    /// Clone `name` from a frozen template: a new identity, no IPSWs, seconds on APFS.
    pub fn create_from_template(&self, name: &str, template_id: &str, options: RunOptions) -> Promise<rt::Result<DeviceCommandResult>> {
        self.run_for(&["vm", "create", name, "--template", template_id, "--skip-first-boot"], 10 * 60_000, options)
    }

    /// Clone `name` from a stopped base machine with a new identity.
    pub fn clone_machine(&self, base: &str, name: &str, options: RunOptions) -> Promise<rt::Result<DeviceCommandResult>> {
        self.run_for(&["vm", "clone", base, name, "--new-identity"], 10 * 60_000, options)
    }

    /// `vm launch` argv: headless, the API on an OS-chosen loopback port (printed once listening).
    pub fn launch_args(&self, name: &str) -> Vec<String> {
        ["vm", "launch", name, "--headless", "--api-listen", "127.0.0.1:0"].map(str::to_owned).to_vec()
    }

    /// `vm stop`.
    pub fn stop(&self, name: &str, options: RunOptions) -> Promise<rt::Result<DeviceCommandResult>> {
        self.run_for(&["vm", "stop", name], 90_000, options)
    }

    /// `vm delete --force`.
    pub fn delete(&self, name: &str, options: RunOptions) -> Promise<rt::Result<DeviceCommandResult>> {
        self.run_for(&["vm", "delete", name, "--force"], 120_000, options)
    }

    /// `host preflight`.
    pub fn preflight(&self, signal: Option<&AbortSignal>) -> Promise<rt::Result<DeviceCommandResult>> {
        self.run_for(&["host", "preflight"], 60_000, RunOptions { signal: signal.cloned(), ..Default::default() })
    }

    /// The argv that builds a template (and the machine `name` cloned from it) from two IPSWs. Needs root on the Mac. Each source must be an
    /// absolute path or an https:// URL (`is_vphone_source`; the settings check it too): nothing that `sudo -n vphone-cli` could read as an
    /// option.
    pub fn create_template_args(&self, name: &str, iphone_source: &str, cloudos_source: &str) -> rt::Result<Vec<String>> {
        todo!()
    }

    /// [`Self::run`] with the command's own default timeout.
    fn run_for(&self, args: &[&str], timeout_ms: i64, options: RunOptions) -> Promise<rt::Result<DeviceCommandResult>> {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        self.run(&args, RunOptions { timeout_ms: options.timeout_ms.or(Some(timeout_ms)), ..options })
    }
}

/// The last meaningful output line of a failed command (no secrets: vphone-cli never prints ours).
pub fn last_line(result: &DeviceCommandResult) -> String {
    todo!()
}

/// A lease's machine: `orq-<leaseId>` (letters, digits and dashes).
pub fn machine_name_for_lease(lease_id: &str) -> String {
    let id: String = lease_id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(48).collect();
    format!("orq-{id}")
}

/// The base machine `vm clone` uses when no template exists.
pub const VPHONE_BASE_MACHINE: &str = "orq-base";
