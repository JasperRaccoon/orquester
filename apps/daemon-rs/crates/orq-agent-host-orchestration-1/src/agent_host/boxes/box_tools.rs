//! Port of apps/daemon/src/agent-host/boxes/box-tools.ts
//!
//! Short commands in a box: the box's login PATH, resolving an agent CLI there (`command -v` / `where.exe`,
//! never the host's PATH), installing it on first use with the registry's own install command, and the `--version` probe.
//!
//! Every command is bounded and killed at its deadline. Output is kept in memory up to a cap; nothing here logs a command's output.
use super::errors::{BoxLaunchError, BoxLaunchErrorCode, describe_box_failure, is_link_drop};
use super::launch_info::{box_path_syntax, join_box_path};
use super::remote_child::{SpawnBoxChildOptions, spawn_box_child};
use crate::registry_pkg::{REGISTRY, RegistryEntryDef};
use indexmap::IndexSet;
use orq_agent_host_session_tools_1::agent_host::support::spawn::ChildExitReason;
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use orq_api_5::api_pkg::BoxOs;
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_boxes_client_1::boxes::client::mux::disconnected_error;
use orq_root_4::boxes::service::toolchain::{NodeScriptOptions, node_script};
use rt::process::{SIGHUP, SIGKILL, Signal};
use rt::stream::Readable;
use rt::{Env, Error, Promise, Result, str16};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// How a [`run_in_box`] command ended, its output decoded and capped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxCommandResult {
    pub code: Option<i64>,
    pub signal: Option<Signal>,
    pub stdout: String,
    pub stderr: String,
}

const DEFAULT_COMMAND_TIMEOUT_MS: i64 = 30_000;
const DEFAULT_OUTPUT_CAP: usize = 256 * 1024;
/// An install downloads a CLI: generous, still bounded.
pub const BOX_INSTALL_TIMEOUT_MS: i64 = 10 * 60_000;

/// What [`run_in_box`] runs.
#[derive(Clone, Debug, Default)]
pub struct RunInBoxInput {
    pub command: String,
    pub args: Vec<String>,
    pub env: Env,
    pub env_unset: Vec<String>,
    /// Absent: the box user's home.
    pub cwd: Option<String>,
    /// Default 30 s.
    pub timeout_ms: Option<i64>,
    /// Per stream, default 256 KiB.
    pub max_output_bytes: Option<usize>,
    /// Named in the deadline's error.
    pub label: String,
}

/// The first `cap` bytes of a stream, as they arrive.
fn collect(stream: &Readable, cap: usize) -> Rc<RefCell<Vec<u8>>> {
    let kept: Rc<RefCell<Vec<u8>>> = Rc::default();
    let into = kept.clone();
    stream.on_data(move |chunk| {
        let mut kept = into.borrow_mut();
        let room = cap - kept.len();
        kept.extend_from_slice(&chunk[..chunk.len().min(room)]);
    });
    kept
}

fn text(bytes: &RefCell<Vec<u8>>) -> String {
    String::from_utf8_lossy(&bytes.borrow()).into_owned()
}

/// `text.trim().split("\n")[0].trim()`.
fn first_line(text: &str) -> &str {
    str16::trim(str16::trim(text).split('\n').next().unwrap_or_default())
}

fn path_variable(os: BoxOs) -> &'static str {
    if os == BoxOs::Win32 { "Path" } else { "PATH" }
}

/// Run one short command in the box and collect its output. Fails only on a spawn failure, the deadline or a dropped link.
pub async fn run_in_box(connection: &Rc<dyn BoxConnection>, input: RunInBoxInput) -> Result<BoxCommandResult> {
    let cap = input.max_output_bytes.unwrap_or(DEFAULT_OUTPUT_CAP);
    let cwd = input.cwd.unwrap_or_else(|| connection.sys().home.clone());
    let child = spawn_box_child(SpawnBoxChildOptions {
        env: input.env,
        env_unset: input.env_unset,
        ..SpawnBoxChildOptions::new(connection.clone(), input.command, input.args, cwd)
    });
    let out = collect(&child.stdout, cap);
    let err = collect(&child.stderr, cap);
    child.stdin.end();
    let exited = child.exited.clone();
    let killed = child.clone();
    let options = DeadlineOptions::new(input.label, input.timeout_ms.unwrap_or(DEFAULT_COMMAND_TIMEOUT_MS));
    let reason = with_deadline(async move { Ok(exited.await) }, options.on_timeout(move || killed.kill_with(SIGKILL).detach())).await?;
    if let ChildExitReason::SpawnError { error } = reason {
        return Err(error);
    }
    // How a command that is not detached ends when the box's link drops under it.
    if reason.signal() == Some(SIGHUP) {
        return Err(disconnected_error().into());
    }
    Ok(BoxCommandResult { code: reason.code(), signal: reason.signal(), stdout: text(&out), stderr: text(&err) })
}

/// The directories a fresh box's installers put CLIs in, beside whatever the login shell says.
fn well_known_bin_dirs(connection: &dyn BoxConnection) -> Vec<String> {
    let sys = connection.sys();
    let at_home = |segments: &[&str]| join_box_path(sys.os, &sys.home, segments);
    if sys.os == BoxOs::Win32 {
        return vec![at_home(&["AppData", "Roaming", "npm"]), at_home(&[".local", "bin"])];
    }
    let mut dirs = vec![
        at_home(&[".local", "bin"]),
        at_home(&[".npm-global", "bin"]),
        // Node.js from the setup's toolchain step: an npm-installed CLI's `#!/usr/bin/env node` finds it.
        at_home(&[".local", "share", "mise", "shims"]),
        at_home(&[".bun", "bin"]),
        at_home(&[".opencode", "bin"]),
        at_home(&[".cargo", "bin"]),
        "/usr/local/bin".to_owned(),
    ];
    if sys.os == BoxOs::Darwin {
        dirs.push("/opt/homebrew/bin".to_owned());
    }
    dirs
}

type ByConnection<T> = Vec<(Weak<dyn BoxConnection>, T)>;
thread_local! {
    /// TS's `WeakMap`, by connection object.
    static LOGIN_PATHS: RefCell<ByConnection<Promise<Result<String>>>> = const { RefCell::new(Vec::new()) };
    /// The PATH the box last reported, for a later probe that fails.
    static REPORTED_PATHS: RefCell<ByConnection<String>> = const { RefCell::new(Vec::new()) };
}

fn known<T: Clone>(entries: &ByConnection<T>, connection: &Rc<dyn BoxConnection>) -> Option<T> {
    entries.iter().find(|(owner, _)| same_connection(owner, connection)).map(|(_, value)| value.clone())
}

/// Keeps `value` for `connection`; entries of connections that are gone go.
fn keep<T>(entries: &mut ByConnection<T>, connection: &Rc<dyn BoxConnection>, value: T) {
    entries.retain(|(owner, _)| owner.strong_count() > 0 && !same_connection(owner, connection));
    entries.push((Rc::downgrade(connection), value));
}

fn same_connection(known: &Weak<dyn BoxConnection>, connection: &Rc<dyn BoxConnection>) -> bool {
    std::ptr::addr_eq(known.as_ptr(), Rc::as_ptr(connection))
}

async fn probe_login_path(connection: Rc<dyn BoxConnection>) -> Result<String> {
    let sys = connection.sys();
    let windows = sys.os == BoxOs::Win32;
    let (command, args) = if windows {
        ("powershell.exe", vec!["-NoProfile", "-NonInteractive", "-Command", "[Console]::Out.Write($env:Path)"])
    } else {
        let shell = if rt::re!(r"(?:^|\/)(?:bash|zsh|sh|dash|ksh)$").test(&sys.shell) { &sys.shell } else { "/bin/sh" };
        (shell, vec!["-lc", r#"printf "%s" "$PATH""#])
    };
    let input = RunInBoxInput {
        command: command.to_owned(),
        args: args.into_iter().map(str::to_owned).collect(),
        label: "box login PATH".into(),
        ..Default::default()
    };
    let ran = run_in_box(&connection, input).await;
    let reported = ran.as_ref().ok().filter(|result| result.code == Some(0)).map_or("", |result| str16::trim(&result.stdout));
    if reported.is_empty() {
        // The probe may end before `box_login_path` keeps it.
        rt::promise::tick().await;
        LOGIN_PATHS.with_borrow_mut(|paths| paths.retain(|(owner, _)| !same_connection(owner, &connection)));
    } else {
        REPORTED_PATHS.with_borrow_mut(|paths| keep(paths, &connection, reported.to_owned()));
    }
    if let Some(dropped) = ran.as_ref().err().filter(|error| is_link_drop(Some(*error))) {
        let message = format!("The box could not report its login PATH: {}", describe_box_failure(dropped));
        return Err(BoxLaunchError::new(BoxLaunchErrorCode::BoxUnavailable, message).with_cause(dropped.clone()).into());
    }
    // No login shell: the well-known dirs and the system defaults still resolve most installs.
    let defaults =
        if windows { r"C:\Windows\System32;C:\Windows" } else { "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" };
    let earlier = REPORTED_PATHS.with_borrow(|paths| known(paths, &connection));
    let fallback = earlier.as_deref().unwrap_or(defaults);
    let delimiter = box_path_syntax(sys.os).delimiter;
    let entries = if reported.is_empty() { fallback } else { reported }.split(delimiter).map(str::to_owned);
    let mut path: IndexSet<String> = entries.chain(well_known_bin_dirs(&*connection)).collect();
    path.shift_remove("");
    Ok(path.into_iter().collect::<Vec<_>>().join(delimiter))
}

/// The PATH a login shell in the box has, plus the installers' usual bin dirs: what a user's own terminal in the box resolves
/// commands against. Probed once per connection object, and again with `refresh` (after an install) or after a failed probe. A probe that
/// lost the box's link fails; any other failed one gives what an earlier probe reported, else the system defaults, with the well-known
/// dirs. The probe starts now.
pub fn box_login_path(connection: &Rc<dyn BoxConnection>, refresh: bool) -> Promise<Result<String>> {
    if let Some(cached) = LOGIN_PATHS.with_borrow(|paths| known(paths, connection)).filter(|_| !refresh) {
        return cached;
    }
    let probe = rt::spawn(probe_login_path(connection.clone()));
    LOGIN_PATHS.with_borrow_mut(|paths| keep(paths, connection, probe.clone()));
    probe
}

/// The absolute path `bin` resolves to in the box under `path`, or `None` when it has none. Fails when the lookup itself failed.
pub async fn resolve_box_command(connection: &Rc<dyn BoxConnection>, bin: &str, path: &str) -> Result<Option<String>> {
    look_up(connection, bin, path).await.map_err(|error| {
        let message = format!("The box could not look up `{bin}`: {}", describe_box_failure(&error));
        BoxLaunchError::new(BoxLaunchErrorCode::BoxUnavailable, message).with_cause(error).into()
    })
}

async fn look_up(connection: &Rc<dyn BoxConnection>, bin: &str, path: &str) -> Result<Option<String>> {
    let stopped = |result: &BoxCommandResult| Error::new(format!("the lookup was stopped by {}", result.signal.map_or("null", Signal::name)));
    if connection.sys().os == BoxOs::Win32 {
        let input = RunInBoxInput {
            command: "where.exe".into(),
            args: vec![bin.to_owned()],
            env: Env::from([("Path".into(), path.to_owned())]),
            label: format!("box where {bin}"),
            ..Default::default()
        };
        let result = run_in_box(connection, input).await?;
        if result.code.ok_or_else(|| stopped(&result))? != 0 {
            return Ok(None);
        }
        let lines: Vec<&str> = result.stdout.split('\n').map(str16::trim).filter(|line| !line.is_empty()).collect();
        let program = lines.iter().find(|line| rt::re!(r"\.(exe|cmd|bat)$", "i").test(line)).or(lines.first());
        return Ok(program.map(|line| (*line).to_owned()));
    }
    let input = RunInBoxInput {
        command: "/bin/sh".into(),
        args: ["-c", "command -v \"$1\"", "sh", bin].map(str::to_owned).into(),
        env: Env::from([("PATH".into(), path.to_owned())]),
        label: format!("box command -v {bin}"),
        ..Default::default()
    };
    let result = run_in_box(connection, input).await?;
    let code = result.code.ok_or_else(|| stopped(&result))?;
    let resolved = first_line(&result.stdout);
    Ok((code == 0 && resolved.starts_with('/')).then(|| resolved.to_owned()))
}

/// Options of [`ensure_box_agent_cli`].
#[derive(Clone, Default)]
pub struct EnsureBoxAgentCliInput {
    /// The box's login PATH ([`box_login_path`]).
    pub path: String,
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
    /// Orquester may install system packages in the box (`HostThreadBox::system_packages`).
    pub system_packages: bool,
    /// Overrides the registry's install command (tests).
    pub install_command: Option<String>,
}

/// What [`ensure_box_agent_cli`] found or installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxAgentCli {
    /// Absolute box path.
    pub bin: String,
    /// The PATH it was found under: a later one than the input's after an install.
    pub path: String,
    pub installed: bool,
}

fn registry_entry(adapter: AgentAdapterId) -> Option<&'static RegistryEntryDef> {
    REGISTRY.agents.iter().find(|entry| entry.chat.is_some_and(|chat| chat.adapter == adapter))
}

fn agent_label(adapter: AgentAdapterId) -> &'static str {
    match adapter {
        AgentAdapterId::Claude => "Claude Code",
        AgentAdapterId::Codex => "Codex",
        AgentAdapterId::Grok => "Grok",
        AgentAdapterId::Antigravity => "Antigravity",
        AgentAdapterId::Opencode => "OpenCode",
        AgentAdapterId::Unknown(id) => id,
    }
}

/// The agent CLI's absolute path in the box. A box without it gets it installed now with the registry's own install command (the same
/// one Settings → Agents runs on the host), through the box's login PATH, after Node.js where that command needs npm and the box has
/// none; a failed install is a [`BoxLaunchError`](super::errors::BoxLaunchError) the chat shows.
pub async fn ensure_box_agent_cli(connection: &Rc<dyn BoxConnection>, adapter: AgentAdapterId, input: EnsureBoxAgentCliInput) -> Result<BoxAgentCli> {
    let entry = registry_entry(adapter);
    let label = agent_label(adapter);
    let bins = entry.map_or_else(|| vec![adapter.as_str()], |entry| entry.bin.to_vec());
    for bin in &bins {
        if let Some(found) = resolve_box_command(connection, bin, &input.path).await? {
            return Ok(BoxAgentCli { bin: found, path: input.path, installed: false });
        }
    }
    let sys = connection.sys();
    let windows = sys.os == BoxOs::Win32;
    let failed = |message: String| Error::from(BoxLaunchError::new(BoxLaunchErrorCode::BoxCliInstallFailed, message));
    let posix = entry.and_then(|entry| entry.install_cmd);
    let registered = if windows { entry.and_then(|entry| entry.install_cmd_win32).or(posix) } else { posix };
    let Some(command) = input.install_command.clone().or_else(|| registered.map(str::to_owned)) else {
        return Err(failed(format!("{label} is not installed in the box, and Orquester has no installer for it.")));
    };
    if rt::re!(r"^npm\s").test(&command) && resolve_box_command(connection, "npm", &input.path).await?.is_none() {
        install_box_node(connection, label, &input).await?;
    }
    if let Some(progress) = &input.on_progress {
        progress(&format!("Installing {label} in the box…"));
    }
    // npm's global packages go under the home, on the lookup PATH (`well_known_bin_dirs`) whichever Node.js runs npm: a system one whose
    // prefix needs root, or mise's, whose bin dir has no shims.
    let mut env = Env::new();
    if !windows {
        env.insert("NPM_CONFIG_PREFIX".into(), join_box_path(sys.os, &sys.home, &[".npm-global"]));
    }
    env.insert(path_variable(sys.os).into(), input.path.clone());
    let (shell, args) = if windows {
        ("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", &command].map(str::to_owned).to_vec())
    } else {
        ("/bin/sh", ["-lc", &command].map(str::to_owned).to_vec())
    };
    let install = RunInBoxInput {
        command: shell.into(),
        args,
        env,
        timeout_ms: Some(BOX_INSTALL_TIMEOUT_MS),
        label: format!("install {label} in the box"),
        ..Default::default()
    };
    let result = run_in_box(connection, install).await.map_err(|error| {
        let message = format!("{label} is not installed in the box, and installing it failed: {}", describe_box_failure(&error));
        Error::from(BoxLaunchError::new(BoxLaunchErrorCode::BoxCliInstallFailed, message).with_cause(error))
    })?;
    if result.code != Some(0) {
        let cause = because(&stderr_tail(&result));
        return Err(failed(format!(
            "{label} is not installed in the box, and `{command}` failed there{cause} Install it in the box's terminal, then send the message again."
        )));
    }
    // An installer may have added a bin dir (npm's global prefix): read the PATH again.
    let refreshed = box_login_path(connection, true).await?;
    let path = match npm_global_bin(connection, &refreshed).await {
        Some(prefix) => format!("{refreshed}{}{prefix}", box_path_syntax(sys.os).delimiter),
        None => refreshed,
    };
    for bin in &bins {
        if let Some(found) = resolve_box_command(connection, bin, &path).await? {
            return Ok(BoxAgentCli { bin: found, path, installed: true });
        }
    }
    Err(failed(format!(
        "{label} was installed in the box but `{}` is still not on its PATH. Open the box's terminal to check the install, then send the message again.",
        bins.first().copied().unwrap_or("undefined")
    )))
}

fn stderr_tail(result: &BoxCommandResult) -> String {
    let lines: Vec<&str> = str16::trim(&result.stderr).split('\n').collect();
    let mut tail = lines[lines.len().saturating_sub(3)..].join(" ");
    tail.truncate(str16::byte_index(&tail, 400));
    tail
}

/// `: <cause>` when there is one, else a full stop.
fn because(cause: &str) -> String {
    if cause.is_empty() { ".".to_owned() } else { format!(": {cause}") }
}

/// Node.js for an npm install, the toolchain step's way: that step may have failed, or the box may predate it.
async fn install_box_node(connection: &Rc<dyn BoxConnection>, label: &str, input: &EnsureBoxAgentCliInput) -> Result<()> {
    let os = connection.sys().os;
    let refused = |message: String| BoxLaunchError::new(BoxLaunchErrorCode::BoxCliInstallFailed, message);
    if os == BoxOs::Win32 {
        return Err(refused(format!(
            "{label} installs with npm, and the box has no Node.js. Install Node.js in the box's terminal, then send the message again."
        ))
        .into());
    }
    if let Some(progress) = &input.on_progress {
        progress("Installing Node.js in the box…");
    }
    let run = RunInBoxInput {
        command: "/bin/sh".into(),
        args: vec!["-c".into(), node_script(NodeScriptOptions { system_packages: os == BoxOs::Linux && input.system_packages })],
        env: Env::from([("PATH".into(), input.path.clone())]),
        timeout_ms: Some(BOX_INSTALL_TIMEOUT_MS),
        label: "install Node.js in the box".into(),
        ..Default::default()
    };
    let failed = |cause: &str| {
        refused(format!(
            "{label} installs with npm, and installing Node.js in the box failed{} Install Node.js in the box's terminal, then send the message again.",
            because(cause)
        ))
    };
    match run_in_box(connection, run).await {
        Ok(result) if result.code == Some(0) => Ok(()),
        Ok(result) => Err(failed(&stderr_tail(&result)).into()),
        Err(error) => Err(failed(&describe_box_failure(&error)).with_cause(error).into()),
    }
}

/// `npm prefix -g`'s bin dir, when npm is there.
async fn npm_global_bin(connection: &Rc<dyn BoxConnection>, path: &str) -> Option<String> {
    let os = connection.sys().os;
    let (command, args) = if os == BoxOs::Win32 {
        ("powershell.exe", vec!["-NoProfile", "-NonInteractive", "-Command", "npm prefix -g"])
    } else {
        ("/bin/sh", vec!["-c", "npm prefix -g"])
    };
    let run = RunInBoxInput {
        command: command.into(),
        args: args.into_iter().map(str::to_owned).collect(),
        env: Env::from([(path_variable(os).into(), path.to_owned())]),
        label: "box npm prefix".into(),
        ..Default::default()
    };
    let result = run_in_box(connection, run).await.ok()?;
    let prefix = str16::trim(&result.stdout);
    if result.code != Some(0) || prefix.is_empty() {
        return None;
    }
    Some(if os == BoxOs::Win32 { prefix.to_owned() } else { join_box_path(os, prefix, &["bin"]) })
}

/// What [`probe_box_version`] runs.
#[derive(Clone, Debug, Default)]
pub struct ProbeBoxVersionInput {
    pub bin: String,
    pub env: Env,
    pub env_unset: Vec<String>,
}

/// `<bin> --version` in the box: its first line, or `None`.
pub async fn probe_box_version(connection: &Rc<dyn BoxConnection>, input: ProbeBoxVersionInput) -> Option<String> {
    let run = RunInBoxInput {
        command: input.bin,
        args: vec!["--version".into()],
        env: input.env,
        env_unset: input.env_unset,
        label: "box --version".into(),
        ..Default::default()
    };
    let result = run_in_box(connection, run).await.ok().filter(|result| result.code == Some(0))?;
    let line = first_line(&result.stdout);
    (!line.is_empty()).then(|| line.to_owned())
}
