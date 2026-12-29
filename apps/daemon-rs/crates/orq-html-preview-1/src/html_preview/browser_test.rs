//! The agent pages' headless Chromium, driven for real. Skipped where the host has no Chromium-family browser on PATH (the "browser missing" path itself runs
//! everywhere).
use super::super::{HtmlPreviewInput, measure_html_page, preview_html_page};
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::{HTML_RENDER_COLUMN_WIDTH, HtmlRenderAppearance, html_render_stock_theme};
use rt::fs::{FileTime, FsWatcher, MkdirOptions, WatchOptions};
use rt::http::create_server;
use rt::testing::{TempDir, temp_dir};
use std::time::Duration;
use tokio::sync::Notify;

fn find_chromium() -> Option<String> {
    let path = rt::env::get("PATH").unwrap_or_default();
    let names = ["chromium", "chromium-browser", "google-chrome", "google-chrome-stable"];
    let found = path.split(':').filter(|dir| !dir.is_empty()).flat_map(|dir| names.map(|name| rt::path::join(&[dir, name]))).find(|p| rt::fs::sync::exists(p));
    if found.is_none() {
        eprintln!("no Chromium-family browser on PATH: skipped");
    }
    found
}

/// Width and height from a PNG's IHDR.
fn png_size(base64: &str) -> (u32, u32) {
    let bytes = rt::base64::decode(base64);
    assert_eq!(&bytes[1..4], b"PNG");
    let at = |i: usize| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap());
    (at(16), at(20))
}

/// A browser over the real Chromium, and its scratch directory. `None` where there is none.
///
/// Real Chromium on a loaded test machine can take longer than the production budgets: those must not turn the rendering tests into budget tests (the budgets
/// have their own tests).
fn real_browser() -> Option<(TempDir, Rc<HtmlPreviewBrowser>)> {
    let scratch = temp_dir("orq-html-preview-test-");
    let opts = HtmlPreviewBrowserOptions { capture_timeout_ms: Some(60_000), measure_timeout_ms: Some(60_000), ..options(&find_chromium()?, &scratch) };
    Some((scratch, HtmlPreviewBrowser::new(opts)))
}
fn options(executable: &str, tmp_dir: &str) -> HtmlPreviewBrowserOptions {
    let executable = executable.to_owned();
    HtmlPreviewBrowserOptions { tmp_dir: Some(tmp_dir.to_owned()), ..HtmlPreviewBrowserOptions::new(move || Some(executable.clone())) }
}
fn page(html: impl Into<HtmlSource>, width: i64) -> HtmlCaptureInput {
    HtmlCaptureInput { html: html.into(), width, url_fragment: String::new(), signal: None }
}
fn cancellable(controller: &AbortController) -> HtmlCaptureInput {
    HtmlCaptureInput { signal: Some(controller.signal()), ..page(fixed(1), 320) }
}
fn widths(html: &str, widths: &[i64]) -> HtmlMeasureInput {
    HtmlMeasureInput { html: html.to_owned(), widths: widths.into(), url_fragment: String::new(), signal: None }
}
fn entries(dir: &str) -> Vec<String> {
    let mut entries = rt::fs::sync::readdir(dir).unwrap();
    entries.sort();
    entries
}
fn nothing_in(dir: &str) {
    assert_eq!(entries(dir), Vec::<String>::new(), "no profile left");
}
#[track_caller]
fn preview_error<T: std::fmt::Debug>(result: Result<T>) -> HtmlPreviewError {
    result.unwrap_err().downcast_ref::<HtmlPreviewError>().cloned().expect("an HtmlPreviewError")
}
#[track_caller]
fn refused<T: std::fmt::Debug>(result: Result<T>, code: HtmlPreviewErrorCode) {
    let error = preview_error(result);
    assert_eq!(error.code, code, "{}", error.message);
}
fn message(level: HtmlConsoleLevel, text: &str) -> HtmlConsoleMessage {
    HtmlConsoleMessage { level, text: text.to_owned() }
}

fn fixed(height: i64) -> String {
    format!(r#"<!doctype html><html><head><style>html,body{{margin:0}}</style></head><body><div style="height:{height}px"></div></body></html>"#)
}

struct ManualTimer {
    ms: i64,
    cancelled: Cell<bool>,
    fired: Cell<bool>,
    on_timeout: Rc<dyn Fn()>,
}
impl ManualTimer {
    #[track_caller]
    fn fire(&self) {
        assert!(!self.cancelled.get() && !self.fired.get(), "a live timer");
        self.fired.set(true);
        (self.on_timeout)();
    }
}

/// Timers the test runs out by hand: none ever fires by itself. They list every one started, in order.
#[derive(Clone, Default)]
struct ManualTimers(Rc<RefCell<Vec<Rc<ManualTimer>>>>);
impl ManualTimers {
    fn start_timer(&self) -> Option<StartTimer> {
        let started = self.0.clone();
        Some(Rc::new(move |on_timeout, ms| {
            let timer = Rc::new(ManualTimer { ms, cancelled: Cell::new(false), fired: Cell::new(false), on_timeout });
            started.borrow_mut().push(timer.clone());
            Rc::new(move || timer.cancelled.set(true))
        }))
    }
    fn all(&self) -> Vec<Rc<ManualTimer>> {
        self.0.borrow().clone()
    }
    fn of(&self, ms: i64) -> Vec<Rc<ManualTimer>> {
        self.all().into_iter().filter(|timer| timer.ms == ms).collect()
    }
    fn live(&self, ms: i64) -> Rc<ManualTimer> {
        self.of(ms).into_iter().find(|timer| !timer.cancelled.get()).unwrap()
    }
}

// html preview browser

/// screenshots the page at the width asked, measuring its content height
#[rt::test]
async fn screenshots_the_page_at_the_width_asked_measuring_its_content_height() {
    let Some((_scratch, browser)) = real_browser() else { return };
    let capture = browser.capture(page(fixed(300), 400)).await.unwrap();
    assert_eq!(capture.content_height, 300);
    assert_eq!(capture.captured_height, 300);
    assert_eq!(png_size(&capture.screenshot.data), (400, 300));
    assert_eq!((capture.screenshot.mime_type, capture.screenshot.width, capture.screenshot.height), (HtmlScreenshotMimeType::Png, 400, 300));
    assert_eq!(capture.console_messages, []);
}

/// caps the capture at 4000px while reporting the whole height
#[rt::test]
async fn caps_the_capture_at_4000px_while_reporting_the_whole_height() {
    let Some((_scratch, browser)) = real_browser() else { return };
    let capture = browser.capture(page(fixed(5000), 320)).await.unwrap();
    assert_eq!(capture.content_height, 5000);
    assert_eq!(capture.captured_height, 4000);
    assert_eq!(png_size(&capture.screenshot.data).1, 4000);
}

/// captures the console (levels, uncaught exceptions with page.html stacks), bounded
#[rt::test]
async fn captures_the_console_levels_uncaught_exceptions_with_page_html_stacks_bounded() {
    let Some((_scratch, browser)) = real_browser() else { return };
    let html = r#"<!doctype html><body><script>
      console.log("checked", 3);
      console.info("info");
      console.warn("careful");
      console.error("bad");
      function explode() { throw new Error("boom"); }
      setTimeout(explode);
    </script><script>setTimeout(() => console.log("after"), 10)</script></body>"#;
    let capture = browser.capture(HtmlCaptureInput { url_fragment: "#orq-theme=%7B%7D".into(), ..page(html, 320) }).await.unwrap();
    let messages = &capture.console_messages;
    let levels: Vec<_> = messages.iter().map(|m| (m.level, m.text.split('\n').next().unwrap())).collect();
    use HtmlConsoleLevel::{Error, Info, Log, Warning};
    assert_eq!(levels[..4], [(Log, "checked 3"), (Info, "info"), (Warning, "careful"), (Error, "bad")]);
    let exception = messages.iter().find(|m| m.text.starts_with("Error: boom")).unwrap_or_else(|| panic!("{messages:?}"));
    assert_eq!(exception.level, Error);
    assert!(rt::re!(r"page\.html:\d+:\d+").test(&exception.text), "{}", exception.text);
    for message in messages {
        assert!(!rt::re!(r"orquester-page\.localhost|orq-theme").test(&message.text), "{}", message.text);
    }

    let before = MAX_CONSOLE_TEXT_CHARS - 1;
    let noisy = format!(r#"<script>for (let i = 0; i < 30; i++) console.log(i === 0 ? "x".repeat({before}) + "\u{{1F600}}" : "line " + i)</script>"#);
    let noisy = browser.capture(page(noisy.as_str(), 320)).await.unwrap().console_messages;
    assert_eq!(noisy.len(), MAX_CONSOLE_MESSAGES + 1);
    assert_eq!(noisy[0].text, format!("{}…", "x".repeat(before)), "cut before the character on the limit");
    assert_eq!(noisy.last(), Some(&message(Warning, "10 more console messages were omitted.")));
}

/// never reaches this machine: every attempt at loopback, v4 or v6, is refused before any server sees it
#[rt::test]
async fn never_reaches_this_machine_every_attempt_at_loopback_is_refused_before_any_server_sees_it() {
    let Some((_scratch, browser)) = real_browser() else { return };
    let requests = Rc::<RefCell<Vec<String>>>::default();
    let mut servers = Vec::new();
    let mut ports = Vec::new();
    for host in ["127.0.0.1", "::1"] {
        let seen = requests.clone();
        let server = create_server(move |request, response| {
            seen.borrow_mut().push(format!("{host} {}", request.url()));
            response.end_with("ok");
        });
        // A WebSocket upgrade is a request too.
        let seen = requests.clone();
        server.on_upgrade(move |request, socket, _| {
            seen.borrow_mut().push(format!("{host} upgrade {}", request.url()));
            socket.destroy();
        });
        server.on_error(|_| {});
        ports.push(server.listen((0, host)).await.is_ok().then(|| server.port()));
        servers.push(server);
    }
    let v4 = ports[0].unwrap();
    let mut targets = vec![("v4", format!("127.0.0.1:{v4}")), ("localhost", format!("localhost:{v4}"))];
    match ports[1] {
        Some(v6) => targets.push(("v6", format!("[::1]:{v6}"))),
        None => eprintln!("no IPv6 loopback on this host: the [::1] case was not run"),
    }
    // Every attempt is awaited to its end and logged, and the capture waits for all of them (the settle step awaits document.fonts.ready).
    let attempts: Vec<String> = targets
        .iter()
        .map(|(name, target)| {
            r#"
          fetch("http://${target}/fetch").then(() => "${name} fetch reached", () => "${name} fetch refused"),
          fetch("http://${target}/keepalive", { method: "POST", body: "x", keepalive: true }).then(() => "${name} keepalive reached", () => "${name} keepalive refused"),
          new Promise((resolve) => { const img = new Image(); img.onload = () => resolve("${name} img reached"); img.onerror = () => resolve("${name} img refused"); img.src = "http://${target}/img.png"; }),
          new Promise((resolve) => { const ws = new WebSocket("ws://${target}/socket"); ws.onopen = () => resolve("${name} ws reached"); ws.onclose = () => resolve("${name} ws refused"); }),
          new Promise((resolve) => { const frame = document.createElement("iframe"); frame.onload = () => resolve("${name} frame settled"); frame.src = "http://${target}/frame"; document.body.append(frame); })"#
                .replace("${target}", target)
                .replace("${name}", name)
        })
        .collect();
    let html = format!(
        r#"<!doctype html><body><script>
        const done = Promise.all([{}]).then((results) => console.log(JSON.stringify(results)));
        Object.defineProperty(document.fonts, "ready", {{ get: () => done.then(() => document.fonts) }});
      </script></body>"#,
        attempts.join(",")
    );
    let capture = browser.capture(page(html, 320)).await.unwrap();
    let logged = capture.console_messages.iter().find(|m| m.level == HtmlConsoleLevel::Log && m.text.starts_with('['));
    let logged = logged.unwrap_or_else(|| panic!("{:?}", capture.console_messages));
    let expected: Vec<String> = targets
        .iter()
        .flat_map(|(name, _)| ["fetch refused", "keepalive refused", "img refused", "ws refused", "frame settled"].map(|end| format!("{name} {end}")))
        .collect();
    assert_eq!(serde_json::from_str::<Vec<String>>(&logged.text).unwrap(), expected);
    assert_eq!(*requests.borrow(), Vec::<String>::new());
    for (server, port) in servers.iter().zip(&ports) {
        if port.is_some() {
            server.close().await.unwrap();
        }
    }
}

/// keeps the main frame on the page
#[rt::test]
async fn keeps_the_main_frame_on_the_page() {
    let Some((_scratch, browser)) = real_browser() else { return };
    for target in ["http://example.invalid/elsewhere", "http://127.0.0.1:9/elsewhere"] {
        let html = format!(r#"{}<script>location.replace("{target}")</script>"#, fixed(120));
        assert_eq!(browser.capture(page(html, 320)).await.unwrap().content_height, 120, "{target}");
    }
}

/// gives every preview a fresh profile: nothing one page stores is seen by the next
#[rt::test]
async fn gives_every_preview_a_fresh_profile_nothing_one_page_stores_is_seen_by_the_next() {
    let Some((scratch, browser)) = real_browser() else { return };
    let stores = r#"<script>localStorage.setItem("seen", "1"); document.cookie = "seen=1; max-age=999"; indexedDB.open("seen");</script>"#;
    browser.capture(page(stores, 320)).await.unwrap();
    let reads = r#"<script>console.log(JSON.stringify([localStorage.getItem("seen"), document.cookie]))</script>"#;
    let second = browser.capture(page(reads, 320)).await.unwrap();
    assert_eq!(second.console_messages, [message(HtmlConsoleLevel::Log, r#"[null,""]"#)]);
    // And the profile itself is gone.
    nothing_in(&scratch);
}

/// gives up at the deadline, killing the browser and removing its profile
#[rt::test]
async fn gives_up_at_the_deadline_killing_the_browser_and_removing_its_profile() {
    let Some(chromium) = find_chromium() else { return };
    let scratch = temp_dir("orq-html-preview-test-");
    let timers = ManualTimers::default();
    let loading = Deferred::<()>::new();
    let l = loading.clone();
    let hurried = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions {
        capture_timeout_ms: Some(2000),
        start_timer: timers.start_timer(),
        // The page's image never answers, so the page never finishes loading.
        proxy: Some(PublicProxyOptions {
            resolve: Some(Rc::new(move |_| {
                l.resolve(());
                Box::pin(std::future::pending())
            })),
            ..Default::default()
        }),
        ..options(&chromium, &scratch)
    });
    let html = r#"<img src="http://stalls.example/never.png"><script>setTimeout(() => { while (true) {} })</script>"#;
    let pending = hurried.capture(page(html, 320));
    // The page is loading (its image went out): its deadline runs out now.
    loading.promise().await;
    let deadline = timers.live(2000);
    deadline.fire();
    let error = preview_error(pending.await);
    assert_eq!(error.code, HtmlPreviewErrorCode::Timeout);
    assert!(error.message.contains("within 2 seconds"), "{}", error.message);
    // Only the deadline ran out: it alone ended the call, its browser killed and gone.
    let fired: Vec<_> = timers.all().into_iter().filter(|timer| timer.fired.get()).collect();
    assert!(fired.len() == 1 && Rc::ptr_eq(&fired[0], &deadline));
    nothing_in(&scratch);
}

/// measures a page at each width, ascending, each from a fresh load
#[rt::test]
async fn measures_a_page_at_each_width_ascending_each_from_a_fresh_load() {
    let Some((_scratch, browser)) = real_browser() else { return };
    let text = format!(r#"<!doctype html><style>html,body{{margin:0}}</style><p style="margin:0">{}</p>"#, "word ".repeat(400));
    let heights = browser.measure(widths(&text, &[1144, 320, 728])).await.unwrap().unwrap();
    assert_eq!(heights.iter().map(|(width, _)| *width).collect::<Vec<_>>(), [320, 728, 1144]);
    assert!(heights[0].1 > heights[1].1 && heights[1].1 > heights[2].1, "{heights:?}");
    // A page that lays itself out once, from the width at load.
    let once = r#"<!doctype html><style>html,body{margin:0}</style><div id="d"></div><script>d.style.height = innerWidth < 500 ? "400px" : "100px"</script>"#;
    assert_eq!(browser.measure(widths(once, &[320, 728])).await.unwrap(), Some(vec![(320, 400), (728, 100)]));
}

/// answers no heights when measuring outlives its budget
#[rt::test]
async fn answers_no_heights_when_measuring_outlives_its_budget() {
    let Some(chromium) = find_chromium() else { return };
    let scratch = temp_dir("orq-html-preview-test-");
    let hurried = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions { measure_timeout_ms: Some(1500), ..options(&chromium, &scratch) });
    assert_eq!(hurried.measure(widths("<script>while (true) {}</script>", &[320])).await.unwrap(), None);
    nothing_in(&scratch);
}

/// keeps a screenshot under the size cap: a PNG too large comes back as JPEG, scaled down as needed
#[rt::test]
async fn keeps_a_screenshot_under_the_size_cap_a_png_too_large_comes_back_as_jpeg() {
    let Some((_scratch, browser)) = real_browser() else { return };
    // Noise does not compress: 1600×4000 of it is far over the cap as PNG.
    let html = r#"<!doctype html><style>html,body{margin:0}</style><canvas id="c" width="1600" height="4000" style="display:block"></canvas><script>
      const context = c.getContext("2d");
      const image = context.createImageData(1600, 4000);
      for (let i = 0; i < image.data.length; i++) image.data[i] = (Math.random() * 256) | 0;
      context.putImageData(image, 0, 0);
    </script>"#;
    let capture = browser.capture(page(html, 1600)).await.unwrap();
    assert_eq!(capture.captured_height, 4000);
    let screenshot = capture.screenshot;
    assert_eq!(screenshot.mime_type, HtmlScreenshotMimeType::Jpeg);
    assert!(screenshot.data.len() <= MAX_SCREENSHOT_BASE64_CHARS, "{}", screenshot.data.len());
    assert_eq!(rt::base64::decode(&screenshot.data)[..3], [0xff, 0xd8, 0xff]);
    assert!(screenshot.width <= 1600 && screenshot.height <= 4000);
    assert_eq!(screenshot.width as f64 / screenshot.height as f64, 1600.0 / 4000.0);
}

/// runs the page source only once it has a slot, and passes its refusal through as it is
#[rt::test]
async fn runs_the_page_source_only_once_it_has_a_slot_and_passes_its_refusal_through_as_it_is() {
    let Some((_scratch, browser)) = real_browser() else { return };
    let made = Rc::new(Cell::new(0));
    let m = made.clone();
    let source = HtmlSource::Make(Box::new(move || {
        m.set(m.get() + 1);
        Box::pin(async { Ok(fixed(50)) })
    }));
    let capture = browser.capture(page(source, 320)).await.unwrap();
    assert_eq!(made.get(), 1);
    assert_eq!(capture.content_height, 50);
    let source = HtmlSource::Make(Box::new(|| Box::pin(async { Err(Error::named("Refusal", "too large")) })));
    let error = browser.capture(page(source, 320)).await.unwrap_err();
    assert_eq!((error.name(), error.message()), ("Refusal", "too large"));
}

// html preview: as a reader sees it

const BACKGROUND_PROBE: &str = r#"<!doctype html><body><script>console.log(getComputedStyle(document.documentElement).getPropertyValue("--background").trim())</script></body>"#;

fn preview(html: impl Into<String>) -> HtmlPreviewInput {
    HtmlPreviewInput { html: html.into(), ..Default::default() }
}

/// themes the page with the stock palette of the appearance asked, dark by default
#[rt::test]
async fn themes_the_page_with_the_stock_palette_of_the_appearance_asked_dark_by_default() {
    let Some((_scratch, browser)) = real_browser() else { return };
    let background = |appearance| html_render_stock_theme(appearance, None).variables["--background"].to_string();
    let dark = preview_html_page(&*browser, preview(BACKGROUND_PROBE)).await.unwrap();
    assert_eq!(dark.console_messages[0].text, background(HtmlRenderAppearance::Dark));
    let input = HtmlPreviewInput { appearance: Some(HtmlRenderAppearance::Light), ..preview(BACKGROUND_PROBE) };
    let light = preview_html_page(&*browser, input).await.unwrap();
    assert_eq!(light.console_messages[0].text, background(HtmlRenderAppearance::Light));
    assert_ne!(dark.console_messages[0].text, light.console_messages[0].text);
}

/// previews at the reply column's width by default, the width clamped to 240..1600
#[rt::test]
async fn previews_at_the_reply_columns_width_by_default_the_width_clamped() {
    let Some((_scratch, browser)) = real_browser() else { return };
    assert_eq!(preview_html_page(&*browser, preview(fixed(100))).await.unwrap().width, HTML_RENDER_COLUMN_WIDTH);
    let narrow = preview_html_page(&*browser, HtmlPreviewInput { width: Some(100), ..preview(fixed(100)) }).await.unwrap();
    assert_eq!(narrow.width, 240);
    assert_eq!(png_size(&narrow.screenshot.data).0, 240);
    let wide = preview_html_page(&*browser, HtmlPreviewInput { width: Some(4000), ..preview(fixed(100)) }).await.unwrap();
    assert_eq!(wide.width, 1600);
}

/// inlines the project's images and reports the ones it cannot show
#[rt::test]
async fn inlines_the_projects_images_and_reports_the_ones_it_cannot_show() {
    let Some((_scratch, browser)) = real_browser() else { return };
    let project = temp_dir("orq-html-preview-project-");
    let outside = temp_dir("orq-html-preview-outside-");
    // A 1×1 PNG.
    let png = rt::base64::decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=");
    let shown = project.write("shots/in.png", &png);
    let secret = outside.write("secret.png", &png);
    let (gone, link) = (project.join("shots/gone.png"), project.join("shots/link.png"));
    rt::fs::symlink(&secret, &link).await.unwrap();
    let html = format!(
        r#"<!doctype html><body>
        <img id="a" src="{shown}">
        <img id="b" src="{gone}">
        <img id="c" src="{link}">
        <script>addEventListener("load", () => console.log([a, b, c].map((img) => img.naturalWidth).join(",")))</script></body>"#
    );
    let input = HtmlPreviewInput { sandbox_root: Some(project.path().to_owned()), ..preview(html) };
    let preview = preview_html_page(&*browser, input).await.unwrap();
    assert_eq!(preview.missing_images, Some(vec![gone]));
    assert_eq!(preview.images_outside_project, Some(vec![link]));
    assert!(preview.console_messages.iter().any(|message| message.text == "1,0,0"), "{:?}", preview.console_messages);
}

/// measures a prepared page at every client width
#[rt::test]
async fn measures_a_prepared_page_at_every_client_width() {
    let Some((_scratch, browser)) = real_browser() else { return };
    let heights = measure_html_page(&*browser, &fixed(240), None).await.unwrap().unwrap();
    assert_eq!(heights, [320, 375, 430, 520, 640, 728, 860, 1000, 1144].map(|width| (width, 240)));
}

// html preview without a browser

/// says no browser is available yet, and that html_render still works
#[rt::test]
async fn says_no_browser_is_available_yet_and_that_html_render_still_works() {
    let none = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions::new(|| None));
    assert!(!none.available());
    let error = preview_error(preview_html_page(&*none, preview(fixed(10))).await);
    assert_eq!(error.code, HtmlPreviewErrorCode::BrowserUnavailable);
    assert!(error.message.contains("no Chromium-family browser") && error.message.contains("html_render still works"), "{}", error.message);
}

/// measures nothing, so a page publishes without heights
#[rt::test]
async fn measures_nothing_so_a_page_publishes_without_heights() {
    let none = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions::new(|| None));
    assert_eq!(measure_html_page(&*none, &fixed(10), None).await.unwrap(), None);
}

/// Changes in a directory, from its own events: `until` looks again after each.
struct Watched {
    watcher: FsWatcher,
    changed: Rc<Notify>,
}
impl Watched {
    fn new(dir: &str) -> Self {
        let changed = Rc::<Notify>::default();
        let c = changed.clone();
        Self { watcher: rt::fs::watch(dir, WatchOptions::default(), move |_| c.notify_one()).unwrap(), changed }
    }
    /// The timeout only bounds a launch that never comes, so it fails here rather than hanging the suite.
    async fn until(&self, ready: impl Fn() -> bool) {
        let wait = async {
            while !ready() {
                self.changed.notified().await;
            }
        };
        tokio::time::timeout(Duration::from_secs(60), wait).await.expect("the launch came");
    }
}
impl Drop for Watched {
    fn drop(&mut self) {
        self.watcher.close();
    }
}

struct FakeChromium {
    dir: TempDir,
    executable: String,
    marks: String,
    watched: Watched,
}
impl FakeChromium {
    fn pids(&self) -> Vec<i64> {
        entries(&self.marks).iter().map(|pid| pid.parse().unwrap()).collect()
    }
    /// The pids of the first `count` to reach their mark, once they have.
    async fn started(&self, count: usize) -> Vec<i64> {
        self.watched.until(|| self.pids().len() >= count).await;
        self.pids()
    }
}
impl Drop for FakeChromium {
    fn drop(&mut self) {
        for pid in self.pids() {
            let _ = rt::process::kill(pid, SIGKILL);
        }
    }
}

/// Another process writes the executable: a child forked by a parallel test would briefly hold our own write descriptor (ETXTBSY).
async fn install_script(dir: &TempDir, script: &str) -> String {
    let (source, executable) = (dir.write("source", script), dir.join("chromium"));
    rt::process::exec_file("install", &["-m", "755", &source, &executable], Default::default()).await.unwrap();
    executable
}

/// A "Chromium" from `script`, which marks a moment of its own by creating a file named after its pid in the directory it is given.
async fn fake_chromium(script: impl FnOnce(&str) -> String) -> FakeChromium {
    let dir = temp_dir("orq-fake-chromium-");
    let marks = dir.join("marks");
    rt::fs::mkdir(&marks, MkdirOptions::default()).await.unwrap();
    let executable = install_script(&dir, &script(&marks)).await;
    let watched = Watched::new(&marks);
    FakeChromium { dir, executable, marks, watched }
}

/// A "Chromium" that starts and then never answers: it marks its start, then sleeps. What a hung or slow launch looks like.
async fn hanging_chromium() -> FakeChromium {
    fake_chromium(|marks| format!("#!/bin/sh\ntouch \"{marks}/$$\"\nexec sleep 300\n")).await
}

/// A "Chromium" that answers puppeteer over the pipe until puppeteer sets up its first tab, then never attaches the tab's page: puppeteer's wait for it has no
/// end of its own, not even once the pipe closes. It marks the moment puppeteer has taken the tab and is waiting.
async fn chromium_stuck_at_first_tab() -> FakeChromium {
    fake_chromium(|marks| {
        r#"#!NODE
const { createReadStream, writeFileSync, writeSync } = require("node:fs");
const send = (...messages) => writeSync(4, messages.map((message) => JSON.stringify(message) + "\0").join(""));
let buffered = "";
createReadStream(null, { fd: 3 }).on("data", (chunk) => {
  buffered += chunk;
  for (let end = buffered.indexOf("\0"); end !== -1; end = buffered.indexOf("\0")) {
    const { id, method, sessionId } = JSON.parse(buffered.slice(0, end));
    buffered = buffered.slice(end + 1);
    if (method === "Target.getBrowserContexts") send({ id, result: { browserContextIds: [] } });
    else if (method === "Target.setAutoAttach" && sessionId === undefined) {
      // The first tab, attached during the initial auto-attach, and in the same read its answer.
      const targetInfo = { targetId: "tab", type: "tab", title: "", url: "about:blank", attached: true, canAccessOpener: false };
      send({ method: "Target.attachedToTarget", params: { sessionId: "tab", targetInfo, waitingForDebugger: false } }, { id, result: {} });
    } else {
      send({ id, sessionId, result: {} });
      // Puppeteer resumes the tab as it takes it, and takes the answer sent with the tab on that same turn.
      if (method === "Runtime.runIfWaitingForDebugger" && sessionId === "tab") writeFileSync("MARKS/" + process.pid, "");
    }
  }
});
"#
        .replace("NODE", &rt::process::node_path())
        .replace("MARKS", marks)
    })
    .await
}

/// Gone, or a zombie awaiting its reap: either way no longer running.
fn not_running(pid: i64) -> bool {
    rt::fs::sync::read_file_to_string(&format!("/proc/{pid}/stat")).map_or(true, |stat| stat.split(' ').nth(2) == Some("Z"))
}

// html preview browser: slots, queue and cancellation

/// a cancel kills a launch that hangs at once, and frees its slot
#[rt::test]
async fn a_cancel_kills_a_launch_that_hangs_at_once_and_frees_its_slot() {
    let fake = hanging_chromium().await;
    let scratch = temp_dir("orq-html-preview-test-");
    // No timer runs out here: the cancels alone end both calls.
    let timers = ManualTimers::default();
    let browser = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions { start_timer: timers.start_timer(), ..options(&fake.executable, &scratch) });
    let (first, second) = (AbortController::new(), AbortController::new());
    let one = browser.capture(cancellable(&first));
    let two = browser.capture(cancellable(&second));
    let pids = fake.started(2).await;
    // Cancellation applies while queued too: the page source is never evaluated.
    let waiting = AbortController::new();
    let made = Rc::new(Cell::new(false));
    let m = made.clone();
    let source = HtmlSource::Make(Box::new(move || {
        m.set(true);
        Box::pin(async { Ok(fixed(1)) })
    }));
    let queued = browser.capture(HtmlCaptureInput { signal: Some(waiting.signal()), ..page(source, 320) });
    waiting.abort();
    refused(queued.await, HtmlPreviewErrorCode::Cancelled);
    assert!(!made.get());
    first.abort();
    second.abort();
    for outcome in rt::promise::all_settled([one, two]).await {
        refused(outcome, HtmlPreviewErrorCode::Cancelled);
    }
    // Each call took down its own bounds as it ended: its queue bound once in a slot, its deadline after.
    assert!(timers.all().iter().all(|timer| timer.cancelled.get() && !timer.fired.get()));
    // Each call ended only once its Chromium had exited.
    assert!(pids.iter().all(|pid| not_running(*pid)));
    // Both slots are free again: a cancelled waiter must not leak either one.
    let (third, fourth) = (AbortController::new(), AbortController::new());
    let three = browser.capture(cancellable(&third));
    let four = browser.capture(cancellable(&fourth));
    assert_eq!(fake.started(4).await.len(), 4);
    third.abort();
    fourth.abort();
    refused(three.await, HtmlPreviewErrorCode::Cancelled);
    refused(four.await, HtmlPreviewErrorCode::Cancelled);
    nothing_in(&scratch);
}

/// launches Chromium with every connection through the proxy, loopback and QUIC included
#[rt::test]
async fn launches_chromium_with_every_connection_through_the_proxy_loopback_and_quic_included() {
    let dir = temp_dir("orq-args-chromium-");
    let args_file = dir.join("args");
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{args_file}.tmp\"\nmv \"{args_file}.tmp\" \"{args_file}\"\nexec sleep 300\n");
    let executable = install_script(&dir, &script).await;
    let own = temp_dir("orq-html-preview-args-");
    let browser = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions { capture_timeout_ms: Some(60_000), ..options(&executable, &own) });
    let watched = Watched::new(&dir);
    let cancel = AbortController::new();
    let running = browser.capture(cancellable(&cancel));
    watched.until(|| rt::fs::sync::exists(&args_file)).await;
    let args = rt::fs::sync::read_file_to_string(&args_file).unwrap();
    let args: Vec<&str> = args.split('\n').collect();
    cancel.abort();
    assert!(running.await.is_err());
    assert!(args.contains(&"--disable-quic"), "{args:?}");
    assert!(args.contains(&"--proxy-bypass-list=<-loopback>"));
    assert!(args.iter().any(|arg| arg.starts_with("--proxy-server=socks5://127.0.0.1:")));
    assert!(args.contains(&"--force-webrtc-ip-handling-policy=disable_non_proxied_udp"));
    // Driven over the pipe only, never a debugging port, from a fresh profile of its own.
    assert!(args.contains(&"--remote-debugging-pipe"));
    assert!(!args.iter().any(|arg| arg.starts_with("--remote-debugging-port")));
    let profiles: Vec<_> = args.iter().filter(|arg| arg.starts_with("--user-data-dir=")).collect();
    assert_eq!(profiles.len(), 1);
    assert!(profiles[0].starts_with(&format!("--user-data-dir={}", own.join(PREVIEW_PROFILE_PREFIX))), "{}", profiles[0]);
}

/// names a browser binary that cannot be started, and never takes it for a sandbox failure
#[rt::test]
async fn names_a_browser_binary_that_cannot_be_started_and_never_takes_it_for_a_sandbox_failure() {
    let own = temp_dir("orq-html-preview-missing-");
    // The registry's cached path, after the browser was removed or upgraded away.
    let gone = own.join("gone/chromium");
    let executable = Rc::new(RefCell::new(gone.clone()));
    let logged = Rc::<RefCell<Vec<String>>>::default();
    let (e, l) = (executable.clone(), logged.clone());
    let browser = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions {
        tmp_dir: Some(own.path().to_owned()),
        log: Some(Rc::new(move |message, error| l.borrow_mut().push(format!("{message}: {}", error.unwrap())))),
        ..HtmlPreviewBrowserOptions::new(move || Some(e.borrow().clone()))
    });
    let error = preview_error(browser.capture(page(fixed(1), 320)).await);
    assert_eq!(error.code, HtmlPreviewErrorCode::BrowserUnavailable);
    assert!([&*gone, "ENOENT", "html_render still works"].iter().all(|part| error.message.contains(part)), "{}", error.message);
    let logged = logged.borrow().clone();
    assert_eq!(logged.len(), 1, "{logged:?}");
    assert!(logged[0].contains(&gone) && logged[0].contains("ENOENT"), "{}", logged[0]);
    nothing_in(&own);
    // Once a browser is back, previews still run sandboxed: nothing was learnt from the missing one.
    let fake = fake_chromium(|marks| format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{marks}/../args\"\ntouch \"{marks}/$$\"\nexec sleep 300\n")).await;
    *executable.borrow_mut() = fake.executable.clone();
    let cancel = AbortController::new();
    let running = browser.capture(cancellable(&cancel));
    fake.started(1).await;
    let args = rt::fs::sync::read_file_to_string(&fake.dir.join("args")).unwrap();
    let args: Vec<&str> = args.split('\n').collect();
    cancel.abort();
    refused(running.await, HtmlPreviewErrorCode::Cancelled);
    assert!(args.contains(&"--remote-debugging-pipe"), "{args:?}");
    assert!(!args.contains(&"--no-sandbox"), "{args:?}");
}

/// names a browser that got no file descriptors as one that could not be started
#[rt::test]
async fn names_a_browser_that_got_no_file_descriptors_as_one_that_could_not_be_started() {
    // Every test of a process shares its open files: this one runs once more, alone and with a low limit.
    const INNER: &str = "ORQ_HTML_PREVIEW_TEST_INNER";
    if std::env::var_os(INNER).is_none() {
        let name = "html_preview::browser::browser_test::names_a_browser_that_got_no_file_descriptors_as_one_that_could_not_be_started";
        let exe = std::env::current_exe().unwrap();
        let run = std::process::Command::new("sh").args(["-c", "ulimit -n 128 && exec \"$0\" \"$@\""]).arg(exe).args([name, "--exact"]).env(INNER, "1").output().unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
        assert!(run.status.success() && stdout.contains("1 passed"), "{stdout}\n{stderr}");
        return;
    }
    let own = temp_dir("orq-html-preview-emfile-");
    let browser = HtmlPreviewBrowser::new(options("/usr/bin/chromium", &own));
    let taken = Rc::<RefCell<Vec<std::fs::File>>>::default();
    let files = taken.clone();
    // Three are left: enough for the proxy, too few for Chromium's two pipes.
    let html = HtmlSource::Make(Box::new(move || {
        let mut files = files.borrow_mut();
        files.extend(std::iter::from_fn(|| std::fs::File::open("/dev/null").ok()));
        let left = files.len() - 3;
        files.truncate(left);
        Box::pin(async { Ok(fixed(1)) })
    }));
    let error = preview_error(browser.capture(page(html, 320)).await);
    taken.borrow_mut().clear();
    assert_eq!(error.code, HtmlPreviewErrorCode::BrowserUnavailable, "{}", error.message);
    assert!(error.message.contains("could not start the Chromium-family browser at /usr/bin/chromium (EMFILE)"), "{}", error.message);
    nothing_in(&own);
}

/// tries the sandbox first at every launch: a Chromium that died as it started turns it off for no later page
#[rt::test]
async fn tries_the_sandbox_first_at_every_launch() {
    // Dies as it starts, noting how it was launched.
    let script = |marks: &str| format!("#!/bin/sh\ncase \" $* \" in *\" --no-sandbox \"*) echo bare ;; *) echo sandboxed ;; esac >> \"{marks}/../launches\"\n");
    let fake = fake_chromium(script).await;
    let scratch = temp_dir("orq-html-preview-test-");
    let browser = HtmlPreviewBrowser::new(options(&fake.executable, &scratch));
    for _page in 0..2 {
        refused(browser.capture(page(fixed(1), 320)).await, HtmlPreviewErrorCode::BrowserFailed);
    }
    let launches = rt::fs::sync::read_file_to_string(&fake.dir.join("launches")).unwrap();
    assert_eq!(launches.lines().collect::<Vec<_>>(), ["sandboxed", "bare", "sandboxed", "bare"]);
}

/// the daemon's stop kills a preview in flight, removes its profile, and refuses any after it
#[rt::test]
async fn the_daemons_stop_kills_a_preview_in_flight_removes_its_profile_and_refuses_any_after_it() {
    let fake = hanging_chromium().await;
    let own = temp_dir("orq-html-preview-stop-");
    let browser = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions { capture_timeout_ms: Some(60_000), ..options(&fake.executable, &own) });
    let running = browser.capture(page(fixed(1), 320));
    let pids = fake.started(1).await;
    browser.stop().await;
    refused(running.await, HtmlPreviewErrorCode::Cancelled);
    assert!(not_running(pids[0]));
    nothing_in(&own);
    refused(browser.capture(page(fixed(1), 320)).await, HtmlPreviewErrorCode::Cancelled);
}

/// at boot, sweeps the stale preview profiles a dead daemon left, never a young one or another name
#[rt::test]
async fn at_boot_sweeps_the_stale_preview_profiles_a_dead_daemon_left_never_a_young_one_or_another_name() {
    let own = temp_dir("orq-html-preview-sweep-");
    // 2026-10-01T12:00:00Z
    let now = 1_790_856_000_000;
    let (old, young) = (format!("{PREVIEW_PROFILE_PREFIX}old"), format!("{PREVIEW_PROFILE_PREFIX}young"));
    for name in [&*old, &young, "someone-elses"] {
        rt::fs::mkdir(&own.join(name), MkdirOptions::default()).await.unwrap();
        rt::fs::utimes(&own.join(name), FileTime::date(now), FileTime::date(now)).await.unwrap();
    }
    let browser = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions { tmp_dir: Some(own.path().to_owned()), ..HtmlPreviewBrowserOptions::new(|| None) });
    // Seen from now, nothing is stale yet.
    assert_eq!(browser.sweep_stale_profiles(Some(now)).await, Vec::<String>::new());
    // Seen from later, the untouched one is; the one touched "later" is still young.
    let later = now + STALE_PROFILE_AGE_MS + 1_000;
    rt::fs::utimes(&own.join(&young), FileTime::date(later), FileTime::date(later)).await.unwrap();
    assert_eq!(browser.sweep_stale_profiles(Some(later)).await, [old]);
    assert_eq!(entries(&own), [&*young, "someone-elses"]);
}

/// a call waiting for a slot is told previews are busy: at its own bound, or at once past the waiting cap
#[rt::test]
async fn a_call_waiting_for_a_slot_is_told_previews_are_busy_at_its_own_bound_or_at_once_past_the_waiting_cap() {
    let fake = hanging_chromium().await;
    let scratch = temp_dir("orq-html-preview-test-");
    let timers = ManualTimers::default();
    let browser = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions {
        capture_timeout_ms: Some(60_000),
        queue_timeout_ms: Some(500),
        start_timer: timers.start_timer(),
        ..options(&fake.executable, &scratch)
    });
    let holders = [AbortController::new(), AbortController::new()];
    let held: Vec<_> = holders.iter().map(|holder| browser.capture(cancellable(holder))).collect();
    fake.started(2).await;
    let made = Rc::new(Cell::new(0));
    let m = made.clone();
    let source = HtmlSource::Make(Box::new(move || {
        m.set(m.get() + 1);
        Box::pin(async { Ok(fixed(1)) })
    }));
    // Waits its bound, never starts its source, and says why.
    let waiting = browser.capture(page(source, 320));
    timers.live(500).fire();
    let error = preview_error(waiting.await);
    assert_eq!((error.code, &*error.message), (HtmlPreviewErrorCode::Busy, PREVIEWS_BUSY_MESSAGE));
    assert_eq!(made.get(), 0);
    // A measurement behind them publishes without heights.
    let measuring = browser.measure(widths(&fixed(1), &[320]));
    timers.live(500).fire();
    assert_eq!(measuring.await.unwrap(), None);
    // Past the waiting cap: refused at once.
    let patient = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions { capture_timeout_ms: Some(60_000), ..options(&fake.executable, &scratch) });
    let patient_holders: Vec<_> = (0..2 + MAX_WAITING_CALLS).map(|_| AbortController::new()).collect();
    let queued: Vec<_> = patient_holders.iter().map(|holder| patient.capture(cancellable(holder))).collect();
    refused(patient.capture(page(fixed(1), 320)).await, HtmlPreviewErrorCode::Busy);
    holders.iter().chain(&patient_holders).for_each(AbortController::abort);
    rt::promise::all_settled(held.into_iter().chain(queued)).await;
    nothing_in(&scratch);
}

/// the deadline runs from the slot's start, not from the queue
#[rt::test]
async fn the_deadline_runs_from_the_slots_start_not_from_the_queue() {
    let fake = hanging_chromium().await;
    let scratch = temp_dir("orq-html-preview-test-");
    let (deadline, queue_bound) = (1_500, 30_000);
    let timers = ManualTimers::default();
    let browser = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions {
        capture_timeout_ms: Some(deadline),
        queue_timeout_ms: Some(queue_bound),
        start_timer: timers.start_timer(),
        ..options(&fake.executable, &scratch)
    });
    let calls = [0, 1, 2].map(|_| browser.capture(page(fixed(1), 320)));
    fake.started(2).await;
    // Two hold the slots, each with its deadline; the third waits, on its queue bound only.
    assert_eq!(timers.of(deadline).len(), 2);
    assert_eq!(timers.of(queue_bound).len(), 3);
    timers.of(deadline)[0].fire();
    let [first, second, third] = calls;
    refused(first.await, HtmlPreviewErrorCode::Timeout);
    // The freed slot went to the third, whose whole deadline starts only now.
    fake.started(3).await;
    let deadlines = timers.of(deadline);
    assert_eq!(deadlines.len(), 3);
    assert!(!deadlines[2].fired.get() && !deadlines[2].cancelled.get());
    deadlines[1..].iter().for_each(|timer| timer.fire());
    refused(second.await, HtmlPreviewErrorCode::Timeout);
    refused(third.await, HtmlPreviewErrorCode::Timeout);
    nothing_in(&scratch);
}

/// the deadline ends a call even where puppeteer would wait forever: Chromium killed while puppeteer sets up its first tab
#[rt::test]
async fn the_deadline_ends_a_call_even_where_puppeteer_would_wait_forever() {
    let fake = chromium_stuck_at_first_tab().await;
    let own = temp_dir("orq-html-preview-stuck-");
    let timers = ManualTimers::default();
    let browser = HtmlPreviewBrowser::new(HtmlPreviewBrowserOptions {
        capture_timeout_ms: Some(20_000),
        start_timer: timers.start_timer(),
        ..options(&fake.executable, &own)
    });
    let pending = browser.capture(page(fixed(1), 320));
    let pids = fake.started(1).await;
    timers.of(20_000)[0].fire();
    refused(pending.await, HtmlPreviewErrorCode::Timeout);
    // It ended only once its Chromium had exited, and left nothing behind.
    assert!(not_running(pids[0]));
    nothing_in(&own);
    // And its slot is free: the next call starts at once (and is cancelled the same way).
    let next = AbortController::new();
    let after = browser.capture(cancellable(&next));
    fake.started(2).await;
    next.abort();
    refused(after.await, HtmlPreviewErrorCode::Cancelled);
    nothing_in(&own);
}
