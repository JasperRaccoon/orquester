//! `node/ChromeLauncher.ts`, `node/BrowserLauncher.ts` and `common/BrowserConnector.ts`: `launch`, `connect`, `defaultArgs`.
use crate::browser::{Browser, BrowserSettings, CdpBrowser, DownloadBehavior};
use crate::connection::Connection;
use crate::errors::ensure;
use crate::page::Viewport;
use crate::process::{Process, ProcessOptions};
use crate::target::TargetType;
use crate::target_manager::TargetFilterCallback;
use crate::transport::{ConnectionTransport, NodeWebSocketTransport, PipeTransport};
use crate::Async;
use rt::fs::RmOptions;
use rt::stream::AnyStream;
use rt::{Env, Error, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `headless`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Headless {
    /// `true`: `--headless=new`.
    #[default]
    New,
    /// `"shell"`: `--headless`, for a `chrome-headless-shell`.
    Shell,
    /// `false`: with windows.
    Off,
}
/// `ignoreDefaultArgs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum IgnoreDefaultArgs {
    #[default]
    None,
    /// `true`: only `args`, and what puppeteer cannot work without.
    All,
    /// All but these.
    These(Vec<String>),
}

/// `LaunchOptions`; write `LaunchOptions { args, ..Default::default() }`, whose values are puppeteer's defaults.
#[derive(Clone)]
pub struct LaunchOptions {
    /// Needed: puppeteer-core finds no browser by itself.
    pub executable_path: String,
    /// `None` is `New`, or `Off` with `devtools`.
    pub headless: Option<Headless>,
    /// `None` is a new temporary one, removed when the browser ends.
    pub user_data_dir: Option<String>,
    /// More arguments. Their `--disable-features` and `--enable-features` are joined with puppeteer's own.
    pub args: Vec<String>,
    pub ignore_default_args: IgnoreDefaultArgs,
    /// Talk over descriptors 3 and 4 rather than a WebSocket; `ws_endpoint()` is then `""`.
    pub pipe: bool,
    /// 0 is any free one.
    pub debugging_port: u16,
    pub devtools: bool,
    /// Milliseconds for the browser to start, and again for its first page; 0 is any time. 30 000.
    pub timeout: i64,
    /// The browser's whole environment; `None` is this process's.
    pub env: Option<Env>,
    /// Kill the browser, then exit with 130, on SIGINT. True.
    pub handle_sigint: bool,
    /// Kill the browser on SIGTERM. True.
    pub handle_sigterm: bool,
    /// Kill the browser on SIGHUP. True.
    pub handle_sighup: bool,
    /// Wait until it opened a page. True.
    pub wait_for_initial_page: bool,
    /// Every page's viewport, 800×600; `None` (TS: `null`) leaves the window's.
    pub default_viewport: Option<Viewport>,
    /// Milliseconds before a command rejects; `None` is 180 000, 0 is never.
    pub protocol_timeout: Option<i64>,
    /// Milliseconds every incoming message is held back.
    pub slow_mo: i64,
    pub accept_insecure_certs: bool,
    pub download_behavior: Option<DownloadBehavior>,
    /// False: pages tell nothing of their requests, and navigations have no response. True.
    pub network_enabled: bool,
    /// Listen to DevTools issues. True.
    pub issues_enabled: bool,
    /// Which targets to attach to at all.
    pub target_filter: Option<TargetFilterCallback>,
}
impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            executable_path: String::new(),
            headless: None,
            user_data_dir: None,
            args: Vec::new(),
            ignore_default_args: IgnoreDefaultArgs::None,
            pipe: false,
            debugging_port: 0,
            devtools: false,
            timeout: 30_000,
            env: None,
            handle_sigint: true,
            handle_sigterm: true,
            handle_sighup: true,
            wait_for_initial_page: true,
            default_viewport: default_viewport(),
            protocol_timeout: None,
            slow_mo: 0,
            accept_insecure_certs: false,
            download_behavior: None,
            network_enabled: true,
            issues_enabled: true,
            target_filter: None,
        }
    }
}

/// `ConnectOptions`: exactly one of `transport` and `browser_ws_endpoint`; the rest as in [`LaunchOptions`].
#[derive(Clone)]
pub struct ConnectOptions {
    pub transport: Option<Rc<dyn ConnectionTransport>>,
    /// `ws://…/devtools/browser/<id>`.
    pub browser_ws_endpoint: Option<String>,
    /// Sent to `browser_ws_endpoint`.
    pub headers: Vec<(String, String)>,
    pub default_viewport: Option<Viewport>,
    pub protocol_timeout: Option<i64>,
    pub slow_mo: i64,
    pub accept_insecure_certs: bool,
    pub download_behavior: Option<DownloadBehavior>,
    pub network_enabled: bool,
    pub issues_enabled: bool,
    pub target_filter: Option<TargetFilterCallback>,
}
impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            transport: None,
            browser_ws_endpoint: None,
            headers: Vec::new(),
            default_viewport: default_viewport(),
            protocol_timeout: None,
            slow_mo: 0,
            accept_insecure_certs: false,
            download_behavior: None,
            network_enabled: true,
            issues_enabled: true,
            target_filter: None,
        }
    }
}
fn default_viewport() -> Option<Viewport> {
    Some(Viewport { width: 800, height: 600, ..Default::default() })
}

/// `puppeteer.connect(options)`: takes over a running browser; closing it asks it to end. Rejects when the endpoint does
/// not answer. As in TS it may never settle, nor may `new_page`, when the browser dies while a target is being set up:
/// race it with the browser's own end.
pub async fn connect(options: ConnectOptions) -> Result<Rc<dyn Browser>> {
    let endpoint = options.browser_ws_endpoint.filter(|e| !e.is_empty());
    let given = |transport: Option<Rc<dyn ConnectionTransport>>| {
        transport.ok_or_else(|| Error::new("Exactly one of browserWSEndpoint, browserURL, transport or channel must be passed to puppeteer.connect"))
    };
    let (transport, url) = match endpoint {
        Some(url) if options.transport.is_none() => {
            let transport: Rc<dyn ConnectionTransport> = NodeWebSocketTransport::create(&url, &options.headers).await?;
            (transport, url)
        }
        Some(_) => (given(None)?, String::new()),
        None => (given(options.transport)?, String::new()),
    };
    let connection = Connection::new(&url, transport, options.slow_mo, options.protocol_timeout);
    let answer = connection.send("Target.getBrowserContexts", Value::Null).await?;
    let ids = answer.get("browserContextIds").and_then(Value::as_array).into_iter().flatten();
    let ids = ids.filter_map(Value::as_str).map(str::to_owned).collect();
    let settings = BrowserSettings {
        default_viewport: options.default_viewport,
        accept_insecure_certs: options.accept_insecure_certs,
        download_behavior: options.download_behavior,
        network_enabled: options.network_enabled,
        issues_enabled: options.issues_enabled,
        target_filter: options.target_filter,
        process: None,
    };
    let c = Rc::downgrade(&connection);
    let close = move || {
        let closed = c.upgrade().map(|c| c.send("Browser.close", Value::Null));
        rt::spawn(async move {
            if let Some(closed) = closed {
                _ = closed.await;
            }
            Ok(())
        })
    };
    Ok(CdpBrowser::create(&connection, ids, settings, Box::new(close)).await?)
}

struct LaunchArguments {
    is_temp_user_data_dir: bool,
    user_data_dir: String,
    args: Vec<String>,
}

/// `puppeteer.launch(options)`: starts a browser of its own and connects to it. When that fails the process is killed.
pub async fn launch(options: LaunchOptions) -> Result<Rc<dyn Browser>> {
    let LaunchArguments { is_temp_user_data_dir, user_data_dir, args } = compute_launch_arguments(&options).await?;
    let executable = options.executable_path.clone();
    ensure(rt::fs::sync::exists(&executable), || format!("Browser was not found at the configured executablePath ({executable})"))?;
    let pipe = args.iter().any(|a| a == "--remote-debugging-pipe");
    let dir = user_data_dir.clone();
    let on_exit = move || -> rt::LocalBoxFuture<'static, Result<()>> {
        Box::pin(async move {
            match is_temp_user_data_dir {
                true => rt::fs::rm(&dir, RmOptions::RECURSIVE_FORCE.max_retries(5)).await,
                false => Ok(()),
            }
        })
    };
    let process = Process::launch(ProcessOptions {
        executable_path: &executable,
        args: &args,
        env: options.env.clone().unwrap_or_else(rt::env::all),
        pipe,
        handle_sigint: options.handle_sigint,
        handle_sigterm: options.handle_sigterm,
        handle_sighup: options.handle_sighup,
        on_exit: Box::new(on_exit),
    })?;
    let connection: Rc<RefCell<Option<Rc<Connection>>>> = Rc::default();
    let closing = Rc::new(Cell::new(false));
    let close: Rc<dyn Fn() -> Async<()>> = {
        let (process, connection) = (process.clone(), connection.clone());
        Rc::new(move || {
            let (process, connection) = (process.clone(), connection.take());
            let closing = closing.replace(true);
            rt::spawn(async move { if closing { Ok(()) } else { close_browser(process, connection).await } })
        })
    };
    let started = start(&options, &process, &connection, pipe, close.clone()).await;
    let browser: Rc<dyn Browser> = match started {
        Ok(b) => b,
        Err(e) => {
            close().detach();
            let logs = process.recent_logs();
            if logs.contains("Failed to create a ProcessSingleton for your profile directory") {
                return Err(Error::new(format!(
                    "The browser is already running for {user_data_dir}. Use a different `userDataDir` or stop the running browser first."
                )));
            }
            if logs.contains("Missing X server") && options.headless == Some(Headless::Off) {
                return Err(Error::new(
                    "Missing X server to start the headful browser. Either set headless to true or use xvfb-run to run your Puppeteer script.",
                ));
            }
            return Err(e);
        }
    };
    if options.wait_for_initial_page
        && let Err(e) = browser.wait_for_target(|t| t.target_type() == TargetType::Page, options.timeout).await {
            browser.close().await?;
            return Err(e);
        }
    Ok(browser)
}
async fn start(
    options: &LaunchOptions,
    process: &Rc<Process>,
    slot: &RefCell<Option<Rc<Connection>>>,
    pipe: bool,
    close: Rc<dyn Fn() -> Async<()>>,
) -> Result<Rc<CdpBrowser>> {
    let (url, transport): (String, Rc<dyn ConnectionTransport>) = if pipe {
        let end = |n: usize| {
            let socket = process.child().stdio.get(n).and_then(Option::as_ref);
            socket.map(|s| s.as_duplex().stream()).ok_or_else(|| Error::type_error("Cannot read properties of null (reading 'on')"))
        };
        (String::new(), PipeTransport::new(&end(3)?.into(), &end(4)?.into()))
    } else {
        let url = process.wait_for_line_output(rt::re!(r"^DevTools listening on (ws:\/\/.*)$"), options.timeout).await?;
        let transport = NodeWebSocketTransport::create(&url, &[]).await?;
        (url, transport)
    };
    let connection = Connection::new(&url, transport, options.slow_mo, options.protocol_timeout);
    *slot.borrow_mut() = Some(connection.clone());
    let settings = BrowserSettings {
        default_viewport: options.default_viewport.clone(),
        accept_insecure_certs: options.accept_insecure_certs,
        download_behavior: options.download_behavior.clone(),
        network_enabled: options.network_enabled,
        issues_enabled: options.issues_enabled,
        target_filter: options.target_filter.clone(),
        process: Some(process.child().clone()),
    };
    CdpBrowser::create(&connection, Vec::new(), settings, Box::new(move || close())).await
}
async fn close_browser(process: Rc<Process>, connection: Option<Rc<Connection>>) -> Result<()> {
    let Some(connection) = connection else {
        // It may still end by itself.
        if rt::time::timeout(5000, process.has_closed()).await.transpose()?.is_none() {
            process.close().detach();
        }
        return Ok(());
    };
    let ended = match connection.send("Browser.close", Value::Null).await {
        Ok(_) => process.has_closed().await,
        Err(e) => Err(e),
    };
    if ended.is_err() { process.close().await } else { Ok(()) }
}

async fn compute_launch_arguments(options: &LaunchOptions) -> Result<LaunchArguments> {
    let mut args = match &options.ignore_default_args {
        IgnoreDefaultArgs::None => default_args(options),
        IgnoreDefaultArgs::These(ignored) => default_args(options).into_iter().filter(|a| !ignored.contains(a)).collect(),
        IgnoreDefaultArgs::All => options.args.clone(),
    };
    if !args.iter().any(|a| a.starts_with("--remote-debugging-")) {
        if options.pipe {
            ensure(options.debugging_port == 0, || "Browser should be launched with either pipe or debugging port - not both.".into())?;
            args.push("--remote-debugging-pipe".into());
        } else {
            args.push(format!("--remote-debugging-port={}", options.debugging_port));
        }
    }
    let given = args.iter().find(|a| a.starts_with("--user-data-dir")).cloned();
    let is_temp_user_data_dir = given.is_none();
    let argument = match given {
        Some(a) => a,
        None => {
            let prefix = rt::path::join(&[&rt::os::tmpdir(), "puppeteer_dev_chrome_profile-"]);
            let argument = format!("--user-data-dir={}", rt::fs::mkdtemp(&prefix).await?);
            args.push(argument.clone());
            argument
        }
    };
    let user_data_dir = argument.split('=').nth(1).ok_or_else(|| Error::new("`--user-data-dir` is malformed"))?.to_owned();
    ensure(!options.executable_path.is_empty(), || "An `executablePath` or `channel` must be specified for `puppeteer-core`".into())?;
    Ok(LaunchArguments { is_temp_user_data_dir, user_data_dir, args })
}

/// `puppeteer.defaultArgs({ headless, devtools, userDataDir, args })`: what `launch` starts the browser with, but for how
/// to talk to it. (TS also takes the features out of the caller's own `args`.)
pub fn default_args(options: &LaunchOptions) -> Vec<String> {
    let mut args = options.args.clone();
    let mut take_features = |flag: &str| {
        let features = get_features(flag, &args);
        if !features.is_empty() {
            args.retain(|a| !a.strip_prefix(flag).is_some_and(|r| r.starts_with('=')));
        }
        features
    };
    let is_true = |name| rt::env::get(name).as_deref() == Some("true");
    let mut disabled: Vec<String> = ["Translate", "AcceptCHFrame", "MediaRouter", "OptimizationHints", "WebUIReloadButton"].map(str::to_owned).into();
    if !is_true("PUPPETEER_TEST_EXPERIMENTAL_CHROME_FEATURES") {
        disabled.extend(["ProcessPerSiteUpToMainFrameThreshold", "IsolateSandboxedIframes"].map(str::to_owned));
    }
    disabled.extend(take_features("--disable-features"));
    let mut enabled = vec!["PdfOopif".to_owned()];
    enabled.extend(take_features("--enable-features"));

    let mut all: Vec<String> = DEFAULT_ARGS.map(str::to_owned).into();
    all.push(format!("--disable-features={}", disabled.join(",")));
    all.push(format!("--enable-features={}", enabled.join(",")));
    if is_true("PUPPETEER_DANGEROUS_NO_SANDBOX") && !args.iter().any(|a| a == "--no-sandbox") {
        all.push("--no-sandbox".into());
    }
    if let Some(dir) = options.user_data_dir.as_ref().filter(|d| !d.is_empty()) {
        // Absolute on any platform is left as it is.
        let absolute = rt::path::is_absolute(dir) || rt::path::win32::is_absolute(dir);
        all.push(format!("--user-data-dir={}", if absolute { dir.clone() } else { rt::path::resolve(&[dir]) }));
    }
    if options.devtools {
        all.push("--auto-open-devtools-for-tabs".into());
    }
    let headless = match options.headless.unwrap_or(if options.devtools { Headless::Off } else { Headless::New }) {
        Headless::New => Some("--headless=new"),
        Headless::Shell => Some("--headless"),
        Headless::Off => None,
    };
    if let Some(headless) = headless {
        all.extend([headless, "--hide-scrollbars", "--mute-audio"].map(str::to_owned));
    }
    all.push("--disable-extensions".into());
    if args.iter().all(|a| a.starts_with('-')) {
        all.push("about:blank".into());
    }
    all.extend(args);
    all
}
/// The values of every `flag=…`, as they are written: `A,B` is one.
fn get_features(flag: &str, args: &[String]) -> Vec<String> {
    let flag = format!("{flag}=");
    let values = args.iter().filter(|a| a.starts_with(&flag)).filter_map(|a| a.split(&flag).nth(1));
    values.map(|v| rt::str16::trim(v).to_owned()).filter(|v| !v.is_empty()).collect()
}
const DEFAULT_ARGS: [&str; 26] = [
    "--allow-pre-commit-input",
    "--disable-background-networking",
    "--disable-background-timer-throttling",
    "--disable-backgrounding-occluded-windows",
    "--disable-breakpad",
    "--disable-client-side-phishing-detection",
    "--disable-component-extensions-with-background-pages",
    "--disable-crash-reporter",
    "--disable-default-apps",
    "--disable-dev-shm-usage",
    "--disable-hang-monitor",
    "--disable-infobars",
    "--disable-ipc-flooding-protection",
    "--disable-popup-blocking",
    "--disable-prompt-on-repost",
    "--disable-renderer-backgrounding",
    "--disable-search-engine-choice-screen",
    "--disable-sync",
    "--enable-automation",
    "--export-tagged-pdf",
    "--force-color-profile=srgb",
    "--generate-pdf-document-outline",
    "--metrics-recording-only",
    "--no-first-run",
    "--password-store=basic",
    "--use-mock-keychain",
];
