//! Port of apps/daemon/src/devices/hosts/box/local-agent-device.ts: the agent-device CLI on this machine for box hosts. The actions
//! layer runs it here, with the host's 0600 `--config` pointing it at the box's agent-device daemon through the forwarded port.
//!
//! The device toolchain owns pinned installs (`toolchain/`): its `tool_bin` and `ensure_tool` are used when it has them. Until it can
//! install, the same layout is installed here (`<devicesToolsDir>/agent-device@<version>`, npm into a staging dir
//! with this daemon's Node, `.install-complete` sentinel, renamed into place; `npm ci --ignore-scripts` from the shipped lockfile), so
//! the toolchain finds it later.
use indexmap::IndexMap;
use orq_config_3::config_pkg::devices_tools_dir;
use orq_devices_1::devices::toolchain::npm_tools::{NPM_CI_ARGS, tool_lock};
use orq_devices_2::devices::toolchain::{DEVICE_TOOL_VERSIONS, DeviceToolName, DeviceToolchain};
use rt::abort::{AbortController, AbortSignal};
use rt::fs::{self, MkdirOptions, RmOptions, sync};
use rt::path::{DELIMITER, dirname, join};
use rt::process::{ExecException, ExecFileOptions, exec_file, node_path};
use rt::{Deferred, Error, Promise, str16};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::LazyLock;

static VERSION: LazyLock<String> = LazyLock::new(|| DEVICE_TOOL_VERSIONS[&DeviceToolName::AgentDevice].to_string());

const INSTALL_TIMEOUT_MS: i64 = 10 * 60_000;

/// An install its callers wait for together.
#[derive(Default)]
struct SharedInstall {
    done: Deferred<rt::Result<String>>,
    /// Aborted once no caller waits any more.
    abort: AbortController,
    waiting: Cell<usize>,
}

thread_local! {
    /// The installs running now, per appdir.
    static INSTALLS: RefCell<IndexMap<String, Rc<SharedInstall>>> = RefCell::default();
}

fn local_agent_device_dir(app_dir: &str) -> String {
    join(&[&devices_tools_dir(app_dir), &format!("agent-device@{}", *VERSION)])
}

fn entry_in(dir: &str) -> String {
    join(&[dir, "node_modules", "agent-device", "bin", "agent-device.mjs"])
}

/// The installed pinned CLI's entry script (the toolchain's, or this layout's), or `None`.
pub fn local_agent_device_entry(app_dir: &str, toolchain: Option<&dyn DeviceToolchain>) -> Option<String> {
    if let Some(bin) = toolchain.and_then(|toolchain| toolchain.tool_bin(DeviceToolName::AgentDevice))
        && let Ok(entry) = sync::realpath(&bin)
    {
        return Some(entry);
    }
    let dir = local_agent_device_dir(app_dir);
    let version = sync::read_file_to_string(&join(&[&dir, ".install-complete"])).ok()?;
    let entry = entry_in(&dir);
    (str16::trim(&version) == *VERSION && sync::exists(&entry)).then_some(entry)
}

/// The argument of [`ensure_local_agent_device`].
#[derive(Clone)]
pub struct EnsureLocalAgentDeviceInput {
    pub app_dir: String,
    pub toolchain: Option<Rc<dyn DeviceToolchain>>,
    pub signal: AbortSignal,
}

/// Install the pinned CLI when missing (one install per appdir at a time); answers its entry script. An abort ends only its own
/// caller's wait; the install stops when its last caller is gone.
pub fn ensure_local_agent_device(input: EnsureLocalAgentDeviceInput) -> Promise<rt::Result<String>> {
    if let Some(ready) = local_agent_device_entry(&input.app_dir, input.toolchain.as_deref()) {
        return Promise::resolved(Ok(ready));
    }
    let signal = input.signal.clone();
    if let Some(reason) = signal.reason() {
        return Promise::resolved(Err(reason));
    }
    let app_dir = input.app_dir.clone();
    let running = INSTALLS.with_borrow(|installs| installs.get(&app_dir).cloned());
    let shared = running.unwrap_or_else(|| start_install(input));
    shared.waiting.set(shared.waiting.get() + 1);
    let answer = Deferred::new();
    let (cancelled, install) = (answer.clone(), shared.clone());
    let id = signal.on_abort(move |reason| {
        cancelled.resolve(Err(reason.clone()));
        install.waiting.set(install.waiting.get() - 1);
        if install.waiting.get() == 0 {
            forget(&app_dir, &install);
            install.abort.abort_with(reason.clone());
        }
    });
    let promise = answer.promise();
    rt::spawn(async move {
        answer.resolve(shared.done.promise().await);
        signal.off(id);
    })
    .detach();
    promise
}

fn start_install(input: EnsureLocalAgentDeviceInput) -> Rc<SharedInstall> {
    let shared = Rc::new(SharedInstall::default());
    INSTALLS.with_borrow_mut(|installs| installs.insert(input.app_dir.clone(), shared.clone()));
    let input = EnsureLocalAgentDeviceInput { signal: shared.abort.signal(), ..input };
    let run = shared.clone();
    rt::spawn(async move {
        let entry = install(&input).await;
        forget(&input.app_dir, &run);
        run.done.resolve(entry);
    })
    .detach();
    shared
}

/// `install` takes no more callers (a later one may have taken its place already).
fn forget(app_dir: &str, install: &Rc<SharedInstall>) {
    INSTALLS.with_borrow_mut(|installs| {
        if installs.get(app_dir).is_some_and(|running| Rc::ptr_eq(running, install)) {
            installs.shift_remove(app_dir);
        }
    });
}

async fn install(input: &EnsureLocalAgentDeviceInput) -> rt::Result<String> {
    // A toolchain that cannot install (yet) fails: the same layout is installed here then.
    if let Some(toolchain) = &input.toolchain
        && toolchain.ensure_tool(DeviceToolName::AgentDevice, &input.signal, None).await.is_ok()
        && let Some(entry) = local_agent_device_entry(&input.app_dir, Some(&**toolchain))
    {
        return Ok(entry);
    }
    input.signal.throw_if_aborted()?;
    let dir = local_agent_device_dir(&input.app_dir);
    let parent = dirname(&dir);
    fs::mkdir(&parent, MkdirOptions::RECURSIVE.mode(0o700)).await?;
    let staging = fs::mkdtemp(&join(&[&parent, ".install-agent-device-"])).await?;
    let installed = install_in(&staging, &dir, &input.signal).await;
    fs::rm(&staging, RmOptions::RECURSIVE_FORCE).await?;
    installed
}

async fn install_in(staging: &str, dir: &str, signal: &AbortSignal) -> rt::Result<String> {
    let version = &*VERSION;
    let node_dir = dirname(&node_path());
    let own_npm = join(&[&node_dir, "npm"]);
    let npm = if sync::exists(&own_npm) { own_npm } else { "npm".to_owned() };
    // The shipped lockfile, no lifecycle scripts (agent-device has no native build).
    let Some(lock) = tool_lock("agent-device", version) else {
        return Err(Error::new(format!("this build ships no lockfile for agent-device@{version}")));
    };
    fs::write_file(&join(&[staging, "package.json"]), lock.package_json).await?;
    fs::write_file(&join(&[staging, "package-lock.json"]), lock.package_lock).await?;
    let args: Vec<&str> = NPM_CI_ARGS.iter().copied().chain(["--prefix", staging]).collect();
    let mut env = rt::env::all();
    let path = format!("{node_dir}{DELIMITER}{}", env.get("PATH").map_or("", String::as_str));
    env.insert("PATH".to_owned(), path);
    env.insert("npm_config_update_notifier".to_owned(), "false".to_owned());
    let options = ExecFileOptions { env: Some(env), timeout: INSTALL_TIMEOUT_MS, max_buffer: Some(8 * 1024 * 1024), signal: Some(signal.clone()), ..Default::default() };
    if let Err(error) = exec_file(&npm, &args, options).await {
        let stderr = error.downcast_ref::<ExecException>().map_or("", |failed| str16::trim(&failed.stderr));
        let lines: Vec<&str> = stderr.split('\n').collect();
        let tail = lines[lines.len().saturating_sub(3)..].join(" ");
        let reason = if tail.is_empty() { error.message() } else { &tail };
        return Err(Error::new(format!("npm ci agent-device@{version} failed: {reason}")));
    }
    if !sync::exists(&entry_in(staging)) {
        return Err(Error::new(format!("npm installed no agent-device@{version} entry")));
    }
    fs::write_file(&join(&[staging, ".install-complete"]), version).await?;
    fs::rm(dir, RmOptions::RECURSIVE_FORCE).await?;
    fs::rename(staging, dir).await?;
    Ok(entry_in(dir))
}

#[cfg(test)]
#[path = "local_agent_device_test.rs"]
mod local_agent_device_test;
