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
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxExecOptions, BoxProcess, BoxProcessExt};
use orq_config_3::config_pkg::is_vphone_source;
use orq_devices_1::devices::errors::{DeviceError, DeviceErrorCodeOrGeneric};
use orq_devices_1::devices::host::DeviceCommandResult;
use rt::abort::AbortSignal;
use rt::json::Value;
use rt::process::SIGTERM;
use rt::stream::Readable;
use rt::string_decoder::StringDecoder;
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Error, Promise, str16};
use std::cell::{Cell, RefCell};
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
    if options.signal.as_ref().is_some_and(AbortSignal::aborted) {
        return Promise::resolved(Err(Error::new("cancelled")));
    }
    let child = match link.exec(BoxExecOptions { command: command.to_owned(), args: args.to_vec(), env: options.env, ..Default::default() }) {
        Ok(child) => child,
        Err(error) => return Promise::resolved(Err(error)),
    };
    let run = Rc::new(BoxRun {
        out: RefCell::default(),
        err: RefCell::default(),
        size: Cell::new(0),
        lines: options.on_line.map(|on_line| [line_splitter(on_line.clone()), line_splitter(on_line)]),
        timer: RefCell::default(),
        abort: RefCell::default(),
        done: Deferred::new(),
    });
    run.collect(&child.stdout(), |run| &run.out, 0);
    run.collect(&child.stderr(), |run| &run.err, 1);
    let (this, killed) = (run.clone(), child.clone());
    let late = format!("{command} {} did not finish in time", args[..args.len().min(3)].join(" "));
    let timer = set_timeout(options.timeout_ms.unwrap_or(120_000), move || {
        killed.kill(Some(SIGTERM));
        this.finish(Err(Error::new(late)));
    });
    run.timer.replace(Some(timer));
    if let Some(signal) = options.signal {
        let (this, killed) = (run.clone(), child.clone());
        let id = signal.on_abort(move |_| {
            killed.kill(Some(SIGTERM));
            this.finish(Err(Error::new("cancelled")));
        });
        run.abort.replace(Some((signal, id)));
    }
    let this = run.clone();
    child.on_error(move |error| this.finish(Err(error.clone())));
    let this = run.clone();
    child.on_exit(move |code, _| this.finish(Ok(code.unwrap_or(-1))));
    run.done.promise()
}

/// One [`run_in_box`].
struct BoxRun {
    out: RefCell<Vec<u8>>,
    err: RefCell<Vec<u8>>,
    /// Bytes kept of both.
    size: Cell<usize>,
    /// Of stdout and of stderr.
    lines: Option<[LineSplitter; 2]>,
    timer: RefCell<Option<Timer>>,
    abort: RefCell<Option<(AbortSignal, u64)>>,
    done: Deferred<rt::Result<DeviceCommandResult>>,
}
impl BoxRun {
    fn collect(self: &Rc<Self>, stream: &Readable, into: fn(&Self) -> &RefCell<Vec<u8>>, index: usize) {
        let run = self.clone();
        stream.on_data(move |chunk| {
            if run.size.get() < OUTPUT_LIMIT {
                into(&run).borrow_mut().extend_from_slice(chunk);
                run.size.set(run.size.get() + chunk.len());
            }
            if let Some(lines) = &run.lines {
                lines[index].push(chunk);
            }
        });
    }
    fn finish(&self, end: rt::Result<i64>) {
        if self.done.is_settled() {
            return;
        }
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        if let Some((signal, id)) = self.abort.take() {
            signal.off(id);
        }
        // Settled first: a line's listener may end the run again.
        let text = |bytes: &RefCell<Vec<u8>>| rt::buffer::to_utf8(&bytes.borrow());
        self.done.resolve(end.map(|exit_code| DeviceCommandResult { exit_code, stdout: text(&self.out), stderr: text(&self.err) }));
        for lines in self.lines.iter().flatten() {
            lines.flush();
        }
    }
}

/// Splits one stream's byte chunks into lines ([`line_splitter`]).
pub struct LineSplitter {
    on_line: Rc<dyn Fn(&str)>,
    decoder: RefCell<StringDecoder>,
    pending: RefCell<String>,
}
impl LineSplitter {
    /// More output: every whole non-blank line in it is handed on.
    pub fn push(&self, chunk: &[u8]) {
        self.pending.borrow_mut().push_str(&self.decoder.borrow_mut().write(chunk));
        loop {
            let line = {
                let mut pending = self.pending.borrow_mut();
                let Some(at) = pending.find(['\r', '\n']) else { break };
                let end = at + if pending[at..].starts_with("\r\n") { 2 } else { 1 };
                let line = pending[..at].to_owned();
                pending.drain(..end);
                line
            };
            if !str16::trim(&line).is_empty() {
                (self.on_line)(&line);
            }
        }
        if str16::len(&self.pending.borrow()) > 64 * 1024 {
            let pending = self.pending.take();
            (self.on_line)(&pending);
        }
    }
    /// The output ended: hand the rest on.
    pub fn flush(&self) {
        let pending = self.pending.take() + &self.decoder.borrow_mut().end();
        if !str16::trim(&pending).is_empty() {
            (self.on_line)(&pending);
        }
    }
}

/// Feed one stream's byte chunks, get whole lines (without `\r`).
pub fn line_splitter(on_line: Rc<dyn Fn(&str)>) -> LineSplitter {
    LineSplitter { on_line, decoder: RefCell::default(), pending: RefCell::default() }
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

fn text(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// The JSON document in a command's stdout (from the first line that opens one, if notes preceded it); `Null` when there is none.
pub fn parse_json_output(stdout: &str) -> Value {
    let trimmed = str16::trim(stdout);
    if let Ok(document) = rt::json::parse(trimmed) {
        return document;
    }
    // Some builds print notes before the document: take the first line that opens one.
    match rt::re!(r"^[[{]", "m").exec(trimmed) {
        Some(open) if open.start() > 0 => rt::json::parse(&trimmed[open.start()..]).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// The list a document is, or holds under `key`.
fn list_in(document: Value, key: &str) -> Vec<Value> {
    match document {
        Value::Array(list) => list,
        Value::Object(mut record) => match record.remove(key) {
            Some(Value::Array(list)) => list,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// One machine of `vm list` or `vm info`; `None` without a name.
pub fn parse_machine(value: &Value) -> Option<VphoneMachine> {
    let record = value.as_object()?;
    let name = text(record.get("name"))?;
    let ios_version = text(record.get("restoreInfo").and_then(|info| info.get("ios")?.get("version")));
    Some(VphoneMachine { name, ios_version, template: text(record.get("template")), udid: text(record.get("udid")) })
}

/// `vm list --json`'s machines.
pub fn parse_machine_list(stdout: &str) -> Vec<VphoneMachine> {
    list_in(parse_json_output(stdout), "machines").iter().filter_map(parse_machine).collect()
}

/// `vm template list --json`'s templates.
pub fn parse_template_list(stdout: &str) -> Vec<VphoneTemplate> {
    let template = |entry: &Value| {
        let record = entry.as_object()?;
        let id = text(record.get("id"))?;
        let summary = text(record.get("key").and_then(|key| key.get("summary"))).unwrap_or_else(|| id.clone());
        Some(VphoneTemplate { id, summary, stale: record.get("stale") == Some(&Value::Bool(true)) })
    };
    list_in(parse_json_output(stdout), "templates").iter().filter_map(template).collect()
}

/// The address `vm launch --api-listen 127.0.0.1:0` reports: `[api] HTTP/WebSocket API: http://127.0.0.1:8765`.
pub fn parse_api_listen_port(line: &str) -> Option<u16> {
    let found = rt::re!(r"\[api\][^\n]*?https?:\/\/(?:127\.0\.0\.1|localhost|\[::1\]):(\d{1,5})\b", "i").exec(line)?;
    found.str(1).parse().ok().filter(|port| *port > 0)
}

/// A stage banner (`=== CFW install (host-mount) ===`), as vphone-cli prints them between the stages of a long command; `None` for any other
/// line. Tolerant of drift: any run of `=` around text.
pub fn parse_stage_banner(line: &str) -> Option<String> {
    Some(rt::re!(r"^\s*={2,}\s*(.+?)\s*={2,}\s*$").exec(line)?.str(1).to_owned())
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
        let result = self.run_for(&["vm", "list", "--json"], 60_000, RunOptions { signal: signal.cloned(), ..Default::default() }).await?;
        if result.exit_code != 0 {
            return Err(Error::new(format!("vphone-cli vm list failed: {}", last_line(&result))));
        }
        Ok(parse_machine_list(&result.stdout))
    }

    /// One machine; `None` when the CLI knows none.
    pub async fn machine_info(&self, name: &str, signal: Option<&AbortSignal>) -> rt::Result<Option<VphoneMachine>> {
        let result = self.run_for(&["vm", "info", name, "--json"], 60_000, RunOptions { signal: signal.cloned(), ..Default::default() }).await?;
        if result.exit_code != 0 {
            return Ok(None);
        }
        Ok(parse_machine(&parse_json_output(&result.stdout)))
    }

    /// Every template; empty when the CLI fails.
    pub async fn list_templates(&self, signal: Option<&AbortSignal>) -> rt::Result<Vec<VphoneTemplate>> {
        let result = self.run_for(&["vm", "template", "list", "--json"], 60_000, RunOptions { signal: signal.cloned(), ..Default::default() }).await?;
        if result.exit_code != 0 {
            return Ok(Vec::new());
        }
        Ok(parse_template_list(&result.stdout))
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
        for (label, source) in [("iPhone", iphone_source), ("cloudOS", cloudos_source)] {
            if !is_vphone_source(source) {
                let message = format!("The {label} IPSW source must be an absolute path on the Mac or an https:// URL.");
                return Err(DeviceError::new(DeviceErrorCodeOrGeneric::InvalidArgument, message).into());
            }
        }
        let args = ["vm", "create", name, "--iphone-source", iphone_source, "--cloudos-source", cloudos_source, "--skip-first-boot"];
        Ok(args.map(str::to_owned).to_vec())
    }

    /// [`Self::run`] with the command's own default timeout.
    fn run_for(&self, args: &[&str], timeout_ms: i64, options: RunOptions) -> Promise<rt::Result<DeviceCommandResult>> {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        self.run(&args, RunOptions { timeout_ms: options.timeout_ms.or(Some(timeout_ms)), ..options })
    }
}

/// The last meaningful output line of a failed command (no secrets: vphone-cli never prints ours).
pub fn last_line(result: &DeviceCommandResult) -> String {
    let output = format!("{}\n{}", result.stderr, result.stdout);
    let last = output.split('\n').map(str16::trim).rfind(|line| !line.is_empty());
    last.map_or_else(|| format!("exit {}", result.exit_code), |line| str16::slice(line, 0, 300).into_owned())
}

/// A lease's machine: `orq-<leaseId>` (letters, digits and dashes).
pub fn machine_name_for_lease(lease_id: &str) -> String {
    let id: String = lease_id.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(48).collect();
    format!("orq-{id}")
}

/// The base machine `vm clone` uses when no template exists.
pub const VPHONE_BASE_MACHINE: &str = "orq-base";

#[cfg(test)]
#[path = "cli_test.rs"]
mod cli_test;
