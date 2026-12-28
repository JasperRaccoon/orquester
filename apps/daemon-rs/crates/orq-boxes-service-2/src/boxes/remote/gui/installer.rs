//! Port of apps/daemon/src/boxes/remote/gui/installer.ts
//!
//! The box GUI installer: probes a Linux box for Chrome and the desktop stack, installs what is missing (as root or through passwordless sudo, with
//! apt or dnf/yum), and checks Chrome's sandbox.
//!
//! Runs are memoized per (box, feature): concurrent callers share one run, a successful result is kept until `forget(box_id)`, a failed one is dropped
//! so the next call retries. A caller's signal aborts only its own wait; when the last waiter of a run leaves, the run is aborted too (the command in
//! the box gets SIGTERM; apt's `dpkg --configure -a` at the next run's start repairs an interrupted install). Commands carry deadlines (probe 1 min,
//! install 15 min, Chrome start 3 min).
use super::shared_run::SharedRun;
use super::probe::{
    BoxGuiFacts, GuiProbeParts, NON_LINUX_BROWSER, NON_LINUX_DESKTOP, box_desktop_install_hint, box_desktop_installs_on_open, browser_font_choices,
    can_install, chrome_supports, desktop_install_plan, evaluate_box_desktop, gui_probe_script, manual_install_command, non_linux_desktop_status,
    package_manager_of, parse_gui_probe,
};
use super::scripts::{
    EXIT_UNSUPPORTED, browser_fonts_script, browser_install_script, chrome_start_script, desktop_install_script, parse_chrome_start,
    sudo_runner_script,
};
use super::types::{
    BoxBrowserRuntime, BoxGuiFeature, BoxGuiInstallOptions, BoxGuiInstaller, BoxGuiInstallerDeps, BoxGuiProgress, BoxGuiStatusOptions,
    BoxGuiUnavailableError,
};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxOs, DesktopHostStatus};
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_desktops_1::desktops::host_status::DesktopHostEvaluation;
use orq_root_4::boxes::service::box_exec::{BoxCommandResult, BoxCommandSpec, RunBoxCommandOptions, redact_setup_text, run_box_command};
use rt::abort::AbortSignal;
use rt::console::Logged;
use rt::{Result, str16};
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

const PROBE_TIMEOUT_MS: i64 = 60_000;
const INSTALL_TIMEOUT_MS: i64 = 15 * 60_000;
const CHROME_START_TIMEOUT_MS: i64 = 3 * 60_000;
/// Lines of the install log a failure message ends with.
const TAIL_LINES: usize = 15;

const NOT_CONNECTED: &str = "The box is not connected right now.";
const NOT_CONNECTED_HINT: &str = "Wait for it to reconnect, then open the tab again.";

enum MemoEntry<T: Clone + 'static> {
    Run(Rc<SharedRun<T>>),
    Value(T),
}

/// The per-box memo of one feature's runs.
type FeatureMemo<T> = Rc<RefCell<IndexMap<String, MemoEntry<T>>>>;

/// Resolves with `box_id`'s kept result, or with its run: the one going, or a new `work(signal, progress)`.
async fn memo_ensure<T: Clone + 'static, F: Future<Output = Result<T>> + 'static>(
    memo: &FeatureMemo<T>,
    box_id: &str,
    work: impl FnOnce(AbortSignal, BoxGuiProgress) -> F,
    options: BoxGuiInstallOptions,
) -> Result<T> {
    if let Some(signal) = &options.signal {
        signal.throw_if_aborted()?;
    }
    let going = match memo.borrow().get(box_id) {
        Some(MemoEntry::Value(value)) => return Ok(value.clone()),
        // An abandoned run is still winding down; a new caller starts afresh rather than inherit its abort.
        Some(MemoEntry::Run(run)) if !run.abandoned() => Some(run.clone()),
        _ => None,
    };
    if let Some(run) = going {
        return run.join(options).await;
    }
    let abandoned = (memo.clone(), box_id.to_string());
    let run = SharedRun::new(work, move || {
        let (memo, box_id) = &abandoned;
        let mut memo = memo.borrow_mut();
        if matches!(memo.get(box_id), Some(MemoEntry::Run(run)) if run.abandoned()) {
            memo.shift_remove(box_id);
        }
    });
    memo.borrow_mut().insert(box_id.into(), MemoEntry::Run(run.clone()));
    let (memo, box_id, held) = (memo.clone(), box_id.to_string(), run.clone());
    rt::spawn(async move {
        let result = held.promise.clone().await;
        let mut memo = memo.borrow_mut();
        if !matches!(memo.get(&box_id), Some(MemoEntry::Run(run)) if Rc::ptr_eq(run, &held)) {
            return;
        }
        match result {
            Ok(value) => memo.insert(box_id, MemoEntry::Value(value)),
            Err(_) => memo.shift_remove(&box_id),
        };
    })
    .detach();
    run.join(options).await
}

fn memo_forget<T: Clone + 'static>(memo: &FeatureMemo<T>, box_id: &str) {
    let entry = memo.borrow_mut().shift_remove(box_id);
    if let Some(MemoEntry::Run(run)) = entry {
        run.abort(BoxGuiUnavailableError::new("The box was removed.").into());
    }
}
/// The daemon's installer.
pub fn create_box_gui_installer(deps: BoxGuiInstallerDeps) -> Rc<dyn BoxGuiInstaller> {
    Rc::new(GuiInstaller { deps, desktops: Rc::default(), browsers: Rc::default() })
}

struct GuiInstaller {
    deps: BoxGuiInstallerDeps,
    desktops: FeatureMemo<DesktopHostStatus>,
    browsers: FeatureMemo<BoxBrowserRuntime>,
}
#[async_trait(?Send)]
impl BoxGuiInstaller for GuiInstaller {
    async fn desktop_status(&self, connection: Rc<dyn BoxConnection>, options: BoxGuiStatusOptions) -> Result<DesktopHostStatus> {
        if connection.sys().os != BoxOs::Linux {
            return Ok(non_linux_desktop_status());
        }
        require_connected(&connection)?;
        let facts = probe(&connection, DESKTOP_PART, &options.signal.unwrap_or_else(AbortSignal::never)).await?;
        Ok(with_hint(&connection, &facts))
    }
    async fn ensure_desktop(&self, connection: Rc<dyn BoxConnection>, options: BoxGuiInstallOptions) -> Result<DesktopHostStatus> {
        if connection.sys().os != BoxOs::Linux {
            return Err(BoxGuiUnavailableError::new(NON_LINUX_DESKTOP).with_hint("Create the project on a Linux box to use a desktop.").into());
        }
        let (deps, link) = (self.deps.clone(), connection.clone());
        memo_ensure(&self.desktops, connection.box_id(), |signal, progress| install_desktop(deps, link, signal, progress), options).await
    }
    async fn ensure_browser(&self, connection: Rc<dyn BoxConnection>, options: BoxGuiInstallOptions) -> Result<BoxBrowserRuntime> {
        if connection.sys().os != BoxOs::Linux {
            let refusal = BoxGuiUnavailableError::new(NON_LINUX_BROWSER);
            return Err(refusal.with_hint("This box's Browser tab uses Chromium on the host instead.").into());
        }
        let (deps, link) = (self.deps.clone(), connection.clone());
        memo_ensure(&self.browsers, connection.box_id(), |signal, progress| install_browser(deps, link, signal, progress), options).await
    }
    fn forget(&self, box_id: &str) {
        memo_forget(&self.desktops, box_id);
        memo_forget(&self.browsers, box_id);
    }
}

const DESKTOP_PART: GuiProbeParts = GuiProbeParts { desktop: true, browser: false };
const BROWSER_PART: GuiProbeParts = GuiProbeParts { desktop: false, browser: true };

fn unavailable<T>(message: impl Into<String>, hint: impl Into<String>) -> Result<T> {
    Err(BoxGuiUnavailableError::new(message).with_hint(hint).into())
}

fn seconds_since(started: i64) -> i64 {
    rt::num::round_i64((rt::time::now_ms() - started) as f64 / 1000.0)
}

// Desktop

async fn install_desktop(
    deps: BoxGuiInstallerDeps,
    connection: Rc<dyn BoxConnection>,
    signal: AbortSignal,
    progress: BoxGuiProgress,
) -> Result<DesktopHostStatus> {
    require_connected(&connection)?;
    progress("Checking the desktop packages in the box");
    let facts = probe(&connection, DESKTOP_PART, &signal).await?;
    let evaluation = evaluate_box_desktop(&facts);
    let (available, missing_packages) = (evaluation.status.available, evaluation.missing_packages);
    let user = connection.sys().user.clone();
    let Some(manager) = package_manager_of(&facts) else {
        if available || missing_packages.is_empty() {
            return usable(with_hint(&connection, &facts), false);
        }
        return unavailable(
            format!(
                "Orquester installs the desktop packages only with apt or dnf/yum, and this box has {}. Missing: {}.",
                facts.package_command.as_deref().unwrap_or("no package manager"),
                missing_packages.join(", ")
            ),
            "Use an Ubuntu, Debian or Fedora image, or install those packages in the box yourself.",
        );
    };
    let plan = desktop_install_plan(&facts, &missing_packages, manager);
    let all = [plan.required.clone(), plan.optional.clone()].concat();
    // Nothing to install (an old tmux is not fixed by installing): the stack is what it is.
    if plan.missing.is_empty() && facts.machine_id {
        return usable(with_hint(&connection, &facts), false);
    }
    if !can_install(&facts) {
        if available || plan.required.is_empty() {
            return usable(with_hint(&connection, &facts), false);
        }
        return unavailable(
            format!(
                "Desktops need {} in this box, and its user {user} has no root access or passwordless sudo to install them.",
                all.iter().filter_map(|choice| choice.first().copied()).collect::<Vec<_>>().join(" ")
            ),
            format!("Install them in the box: {}", manual_install_command(manager, &all)),
        );
    }
    if !plan.missing.is_empty() {
        progress(&format!("Installing {} in the box; the first desktop takes a few minutes.", plan.missing.join(" ")));
    }
    let started = rt::time::now_ms();
    let spec = ScriptSpec {
        script: desktop_install_script(manager, &plan.required, &plan.optional),
        args: vec![],
        as_root: true,
        timeout_ms: INSTALL_TIMEOUT_MS,
        what: "Installing the desktop packages",
    };
    let failure = match run_script(&connection, spec, Some(&facts), &signal, Some(progress.clone())).await {
        Ok(result) if result.code == Some(0) => None,
        Ok(result) => {
            warn(&deps, "box desktop install failed", &connection, BoxGuiFeature::Desktop, &result);
            let message =
                format!("{}\n{}", failure_prefix(&connection, &result, "Installing the desktop packages in the box"), tail_lines(&result.tail));
            let hint = format!(
                "Install them in the box yourself ({}), then open the desktop again.",
                manual_install_command(manager, if plan.required.is_empty() { &all } else { &plan.required })
            );
            Some(BoxGuiUnavailableError::new(message).with_hint(hint).into())
        }
        Err(error) if signal.aborted() || error.downcast_ref::<BoxGuiUnavailableError>().is_none() => return Err(error),
        Err(error) => Some(error),
    };
    match failure {
        None => progress(&format!("Installed in {} s; checking again", seconds_since(started))),
        Some(_) if available && connection.connected() => progress("Could not add every optional package; the desktop works without them."),
        Some(error) => return Err(error),
    }
    let after = probe(&connection, DESKTOP_PART, &signal).await?;
    let status = usable(with_hint(&connection, &after), true)?;
    progress("The desktop stack is ready.");
    Ok(status)
}

fn with_hint(connection: &Rc<dyn BoxConnection>, facts: &BoxGuiFacts) -> DesktopHostStatus {
    let DesktopHostEvaluation { status, missing_packages } = evaluate_box_desktop(facts);
    DesktopHostStatus {
        install_hint: box_desktop_install_hint(facts, &missing_packages, &connection.sys().user),
        installs_on_open: box_desktop_installs_on_open(facts, &missing_packages).then_some(true),
        ..status
    }
}

// Browser

async fn install_browser(
    deps: BoxGuiInstallerDeps,
    connection: Rc<dyn BoxConnection>,
    signal: AbortSignal,
    progress: BoxGuiProgress,
) -> Result<BoxBrowserRuntime> {
    require_connected(&connection)?;
    progress("Looking for Chrome or Chromium in the box");
    let mut facts = probe(&connection, BROWSER_PART, &signal).await?;
    for skipped in &facts.chrome_skipped {
        progress(&format!("Skipped {skipped}: a snap shim or a binary that does not start"));
    }
    if facts.chrome.is_none() {
        if !chrome_supports(&facts.machine) {
            let machine = if facts.machine.is_empty() { "this" } else { &facts.machine };
            return unavailable(
                format!("Google Chrome has no Linux build for {machine} boxes."),
                "Use an x86-64 or arm64 box for the in-box browser.",
            );
        }
        let Some(manager) = package_manager_of(&facts) else {
            return unavailable(
                format!(
                    "There is no Chrome or Chromium in this box, and Orquester installs one only with apt or dnf/yum (this box has {}).",
                    facts.package_command.as_deref().unwrap_or("no package manager")
                ),
                "Install Chrome or Chromium (not the snap) in the box, or use an Ubuntu, Debian or Fedora image.",
            );
        };
        if !can_install(&facts) {
            return unavailable(
                format!(
                    "There is no Chrome or Chromium in this box, and its user {} has no root access or passwordless sudo to install one.",
                    connection.sys().user
                ),
                "Install google-chrome-stable (or Chromium, not the snap) in the box, then open the tab again.",
            );
        }
        progress("Installing Google Chrome from Google's signed repository; this takes a minute or two.");
        let started = rt::time::now_ms();
        let spec = ScriptSpec {
            script: browser_install_script(manager),
            args: vec![],
            as_root: true,
            timeout_ms: INSTALL_TIMEOUT_MS,
            what: "Installing Google Chrome",
        };
        let result = run_script(&connection, spec, Some(&facts), &signal, Some(progress.clone())).await?;
        if result.code == Some(EXIT_UNSUPPORTED) {
            return unavailable(
                "Google Chrome has no Linux build for this box's architecture.",
                "Use an x86-64 or arm64 box for the in-box browser.",
            );
        }
        if result.code != Some(0) {
            warn(&deps, "box browser install failed", &connection, BoxGuiFeature::Browser, &result);
            return unavailable(
                format!("{}\n{}", failure_prefix(&connection, &result, "Installing Google Chrome in the box"), tail_lines(&result.tail)),
                "Install google-chrome-stable (or Chromium, not the snap) in the box yourself, then open the tab again.",
            );
        }
        progress(&format!("Installed in {} s", seconds_since(started)));
        facts = probe(&connection, BROWSER_PART, &signal).await?;
    }
    let Some(chrome) = facts.chrome.clone() else {
        return unavailable(
            "Google Chrome was installed, but the box has no working chrome binary.",
            "Check `google-chrome-stable --version` in a box terminal.",
        );
    };
    add_browser_fonts(&deps, &connection, &facts, &signal, &progress).await?;
    progress(&format!("Starting {} once to check its sandbox", if chrome.version.is_empty() { &chrome.path } else { &chrome.version }));
    let sys = connection.sys();
    let root = facts.uid == Some(0) || sys.is_root;
    let try_sandbox = !root && !sys.container;
    let spec = ScriptSpec {
        script: chrome_start_script(),
        args: vec![chrome.path.clone(), if try_sandbox { "1" } else { "0" }.into()],
        as_root: false,
        timeout_ms: CHROME_START_TIMEOUT_MS,
        what: "Starting Chrome",
    };
    let result = run_script(&connection, spec, Some(&facts), &signal, None).await?;
    let start = parse_chrome_start(&result.stdout);
    let runtime = |no_sandbox| BoxBrowserRuntime { chromium_path: chrome.path.clone(), no_sandbox };
    if start.sandbox == Some(true) {
        progress("Chrome starts with its sandbox.");
        return Ok(runtime(false));
    }
    if start.no_sandbox == Some(true) {
        progress(if root {
            "Chrome runs without its sandbox: the box user is root."
        } else if connection.sys().container {
            "Chrome runs without its sandbox: the box is a container."
        } else {
            "Chrome's sandbox cannot start in this box (user namespaces are blocked); it runs without it."
        });
        return Ok(runtime(true));
    }
    warn(&deps, "box chrome does not start", &connection, BoxGuiFeature::Browser, &result);
    let log = if start.log.is_empty() { tail_lines(&result.tail) } else { start.log.join("\n") };
    unavailable(
        format!("Chrome is installed at {} but does not start in this box:\n{log}", chrome.path),
        "Open a box terminal and run it with --headless=new to see why.",
    )
}

/// CJK and color emoji fonts for the in-box browser, when the box lacks them and can install: without them Chinese, Japanese and Korean pages and
/// emoji render as boxes. Best effort: a font that cannot be installed is a progress line, never the browser's failure.
async fn add_browser_fonts(
    deps: &BoxGuiInstallerDeps,
    connection: &Rc<dyn BoxConnection>,
    facts: &BoxGuiFacts,
    signal: &AbortSignal,
    progress: &BoxGuiProgress,
) -> Result<()> {
    let Some(manager) = package_manager_of(facts).filter(|_| can_install(facts)) else { return Ok(()) };
    let fonts = browser_font_choices(facts, manager);
    if fonts.is_empty() {
        return Ok(());
    }
    progress("Adding CJK and emoji fonts for the browser");
    let spec = ScriptSpec {
        script: browser_fonts_script(manager, &fonts),
        args: vec![],
        as_root: true,
        timeout_ms: INSTALL_TIMEOUT_MS,
        what: "Installing the browser's fonts",
    };
    let result = run_script(connection, spec, Some(facts), signal, Some(progress.clone())).await?;
    if result.code != Some(0) {
        warn(deps, "box browser fonts install failed", connection, BoxGuiFeature::Browser, &result);
        progress("Could not add the CJK and emoji fonts; such text may show as boxes.");
    }
    Ok(())
}

// Running commands in the box

async fn probe(connection: &Rc<dyn BoxConnection>, parts: GuiProbeParts, signal: &AbortSignal) -> Result<BoxGuiFacts> {
    let spec = ScriptSpec { script: gui_probe_script(parts), args: vec![], as_root: false, timeout_ms: PROBE_TIMEOUT_MS, what: "Checking the box" };
    let result = run_script(connection, spec, None, signal, None).await?;
    if result.code != Some(0) {
        let message = format!("{}\n{}", failure_prefix(connection, &result, "Checking the box"), tail_lines(&result.tail));
        let hint = (!connection.connected()).then(|| NOT_CONNECTED_HINT.to_string());
        return Err(BoxGuiUnavailableError { message, hint }.into());
    }
    Ok(parse_gui_probe(&result.stdout))
}

struct ScriptSpec {
    script: String,
    args: Vec<String>,
    as_root: bool,
    timeout_ms: i64,
    what: &'static str,
}

/// Run a POSIX script in the box (`sh -c <script> sh <args…>`), as root through `sudo -n` when `as_root` and the box user is not root. Resolves with
/// its exit status; a deadline or a command that cannot start becomes a [`BoxGuiUnavailableError`]; the caller's abort fails with its reason.
async fn run_script(
    connection: &Rc<dyn BoxConnection>,
    spec: ScriptSpec,
    facts: Option<&BoxGuiFacts>,
    signal: &AbortSignal,
    progress: Option<BoxGuiProgress>,
) -> Result<BoxCommandResult> {
    let sh_args = ["-c".to_string(), spec.script, "sh".into()].into_iter().chain(spec.args);
    let root = facts.map_or_else(|| connection.sys().is_root, |facts| facts.uid == Some(0));
    let args =
        if spec.as_root && !root { ["-c".to_string(), sudo_runner_script(), "sh".into()].into_iter().chain(sh_args).collect() } else { sh_args.collect() };
    let command = BoxCommandSpec { command: "/bin/sh".into(), args, ..Default::default() };
    let deadline = AbortSignal::timeout(spec.timeout_ms);
    // apt repeats "Waiting for cache lock: … held by process N" every second while another install runs: one line says it.
    let previous = RefCell::new(String::new());
    let on_line = progress.map(|progress| -> Rc<dyn Fn(&str)> {
        Rc::new(move |line: &str| {
            let text = redact_setup_text(line);
            let text = str16::trim_end(&text);
            if text.is_empty() || *previous.borrow() == text {
                return;
            }
            previous.replace(text.to_string());
            progress(text);
        })
    });
    let options = RunBoxCommandOptions { signal: AbortSignal::any(&[signal.clone(), deadline.clone()]), on_line };
    let error = match run_box_command(&**connection, command, options).await {
        Ok(result) => return Ok(result),
        Err(error) => error,
    };
    signal.throw_if_aborted()?;
    let what = spec.what;
    if deadline.aborted() {
        return unavailable(
            format!("{what} did not finish within {} min.", spec.timeout_ms / 60_000),
            "Open a box terminal to see what it is waiting for, then try again.",
        );
    }
    require_connected(connection)?;
    Err(BoxGuiUnavailableError::new(format!("{what} could not run in the box: {}", error.message())).into())
}

fn warn(deps: &BoxGuiInstallerDeps, message: &str, connection: &Rc<dyn BoxConnection>, feature: BoxGuiFeature, result: &BoxCommandResult) {
    if let Some(logger) = &deps.logger {
        let fields = [
            ("boxId", Logged::from(connection.box_id())),
            ("feature", Logged::from(feature.as_str())),
            ("code", Logged::from(result.code)),
            ("signal", Logged::from(result.signal.clone())),
        ];
        logger.warn(message, &fields);
    }
}

/// `status` when a desktop can start; else the refusal saying why (required tools missing, tmux too old).
fn usable(status: DesktopHostStatus, installed: bool) -> Result<DesktopHostStatus> {
    if status.available {
        return Ok(status);
    }
    let missing: Vec<&str> = status.tools.iter().filter(|tool| tool.required && tool.path.is_none()).map(|tool| tool.name.as_str()).collect();
    let mut reasons = vec![];
    if !missing.is_empty() {
        reasons.push(format!("{} {}missing", missing.join(", "), if installed { "still " } else { "" }));
    }
    reasons.extend(status.warnings.iter().filter(|warning| warning.starts_with("tmux")).cloned());
    let why = if reasons.is_empty() { "the desktop tools are unusable".to_string() } else { reasons.join("; ") };
    unavailable(
        if installed {
            format!("The desktop packages are installed, but a desktop still cannot start in this box: {why}.")
        } else {
            format!("A desktop cannot start in this box: {why}.")
        },
        "Use a newer Ubuntu, Debian or Fedora image for desktops.",
    )
}

fn require_connected(connection: &Rc<dyn BoxConnection>) -> Result<()> {
    if connection.connected() { Ok(()) } else { unavailable(NOT_CONNECTED, NOT_CONNECTED_HINT) }
}

/// "<what> failed (exit 3):" or, when the link dropped mid-way, that.
fn failure_prefix(connection: &Rc<dyn BoxConnection>, result: &BoxCommandResult, what: &str) -> String {
    match result.code {
        None if !connection.connected() => format!("{what} stopped: the box disconnected."),
        None => format!("{what} failed (signal {}):", result.signal.as_deref().unwrap_or("unknown")),
        Some(code) => format!("{what} failed (exit {code}):"),
    }
}

fn tail_lines(tail: &str) -> String {
    let lines: Vec<&str> = rt::re!(r"\r?\n").split(tail).into_iter().map(str16::trim_end).filter(|line| !line.is_empty()).collect();
    lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n")
}

#[cfg(test)]
#[path = "installer_test.rs"]
mod installer_test;
