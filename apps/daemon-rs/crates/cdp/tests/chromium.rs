//! Against a real Chromium, where this host has one: headless, over a temporary profile, and never on the network.
use cdp::*;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

fn chromium() -> Option<String> {
    let path = rt::env::get("PATH").unwrap_or_default();
    let names = ["chromium", "chromium-browser", "google-chrome", "google-chrome-stable"];
    let found = path.split(':').flat_map(|dir| names.map(|n| format!("{dir}/{n}"))).find(|p| rt::fs::sync::exists(p));
    if found.is_none() {
        eprintln!("no Chromium on PATH: skipped");
    }
    found
}
/// `profile` is `None` for puppeteer's own temporary one, under `dir` all the same.
fn options(dir: &TempDir, pipe: bool) -> Option<LaunchOptions> {
    rt::env::set("TMPDIR", dir.path());
    let mut args: Vec<String> = ["--no-default-browser-check", "--disable-gpu", "--proxy-server=127.0.0.1:9"].map(str::to_owned).into();
    if rt::process::getuid() == 0 {
        args.push("--no-sandbox".into());
    }
    Some(LaunchOptions { executable_path: chromium()?, args, pipe, default_viewport: None, timeout: 60_000, ..Default::default() })
}
fn profiles(dir: &TempDir) -> usize {
    rt::fs::sync::readdir(dir.path()).unwrap().iter().filter(|n| n.starts_with("puppeteer_dev_chrome_profile-")).count()
}
fn next<E: Clone + 'static>(emitter: &rt::events::Emitter<E>) -> rt::Promise<E> {
    let found = rt::Deferred::new();
    let f = found.clone();
    emitter.once(move |e| _ = f.resolve(e.clone()));
    found.promise()
}

#[rt::test]
async fn a_tab_as_the_daemon_drives_it() {
    let dir = temp_dir("cdp-chromium-");
    let Some(options) = options(&dir, false) else { return };
    let browser = launch(options).await.unwrap();
    assert!(browser.ws_endpoint().starts_with("ws://127.0.0.1:"), "{}", browser.ws_endpoint());
    assert!(browser.version().await.unwrap().contains("Chrome/"));
    let page = browser.new_page().await.unwrap();
    let cdp = page.create_cdp_session().await.unwrap();
    let frame = rt::Deferred::new();
    let (f, c) = (frame.clone(), Rc::downgrade(&cdp));
    cdp.on("Page.screencastFrame", move |params| {
        if let Some(c) = c.upgrade() {
            c.send("Page.screencastFrameAck", json!({ "sessionId": params["sessionId"] })).detach();
        }
        f.resolve(rt::base64::decode(params["data"].as_str().unwrap()));
    });
    page.goto("data:text/html,<title>one</title><h1>one", GoToOptions::default()).await.unwrap();
    cdp.send("Page.startScreencast", json!({ "format": "jpeg", "quality": 60, "everyNthFrame": 1 })).await.unwrap();
    assert_eq!(frame.promise().await[..3], [0xff, 0xd8, 0xff]);
    cdp.send("Page.stopScreencast", serde_json::Value::Null).await.unwrap();
    cdp.remove_all_listeners("Page.screencastFrame");

    // Another client of the same browser sees the same page, and leaves the browser as it is.
    let other = connect(ConnectOptions { browser_ws_endpoint: Some(browser.ws_endpoint()), ..Default::default() }).await.unwrap();
    let pages = other.pages().await.unwrap();
    let titles = rt::promise::all(pages.iter().map(|p| p.title())).await.unwrap();
    assert!(titles.contains(&"one".to_owned()), "{titles:?}");
    drop(pages);
    other.disconnect().await.unwrap();
    assert!(browser.connected() && !other.connected());

    let image = page.screenshot(ScreenshotOptions { path: Some(dir.join("shot.webp")), ..Default::default() }).await.unwrap();
    assert_eq!(&image[8..12], b"WEBP");
    assert_eq!(rt::fs::sync::read_file(&dir.join("shot.webp")).unwrap(), image);
    page.close().await.unwrap();
    assert!(page.is_closed());
    assert_eq!(profiles(&dir), 1);
    let child = browser.process().unwrap();
    browser.close().await.unwrap();
    assert!(!child.is_running() && !browser.connected());
    assert_eq!(profiles(&dir), 0, "its temporary profile is gone when close resolves");
    browser.close().await.unwrap();
}

#[rt::test]
async fn a_page_answered_by_interception_over_a_pipe() {
    let dir = temp_dir("cdp-chromium-");
    let Some(options) = options(&dir, true) else { return };
    let browser = launch(LaunchOptions { download_behavior: Some(DownloadBehavior { policy: DownloadPolicy::Deny, download_path: None }), ..options }).await.unwrap();
    assert_eq!(browser.ws_endpoint(), "");
    let page = browser.new_page().await.unwrap();
    page.set_viewport(Some(Viewport { width: 300, height: 200, ..Default::default() })).await.unwrap();
    page.set_request_interception(true).await.unwrap();
    // Large both ways: a body and a screenshot span many chunks of the pipe.
    let noise: String = (0..600_000u32).map(|i| char::from(b'a' + (i.wrapping_mul(2654435761) >> 28) as u8)).collect();
    page.events().request.on(move |request| {
        let body = format!("<style>p{{height:3000px;background:linear-gradient(red,blue)}}</style><p></p><!--{noise}--><script>console.warn('é', document.documentElement.innerHTML.length); setTimeout(() => {{ throw new TypeError('later') }})</script>");
        let answer = if request.is_navigation_request() {
            request.respond(ResponseForRequest { status: 200, content_type: Some("text/html; charset=utf-8".into()), body: body.into(), ..Default::default() })
        } else {
            request.abort("aborted")
        };
        answer.detach();
    });
    let said = next(&page.events().console);
    let threw = next(&page.events().pageerror);
    let response = page.goto("http://page.test/", GoToOptions { timeout: Some(0), ..Default::default() }).await.unwrap().unwrap();
    assert_eq!((response.status(), response.ok()), (200, true));
    let said = said.await;
    assert_eq!((said.message_type(), said.location().url.as_deref()), ("warn", Some("http://page.test/")));
    assert!(said.text().starts_with("é 600"), "{}", said.text());
    assert!(threw.await.to_string().starts_with("TypeError: later"));
    assert_eq!(response.text().await.unwrap().len(), response.buffer().await.unwrap().len());
    let clip = Some(ScreenshotClip { width: 300.0, height: 3000.0, ..Default::default() });
    let data = page.screenshot_base64(ScreenshotOptions { image_type: Some(ImageFormat::Png), clip, capture_beyond_viewport: Some(true), ..Default::default() }).await.unwrap();
    assert_eq!(rt::base64::decode(data)[16..24], [0, 0, 1, 44, 0, 0, 11, 184]);
    browser.close().await.unwrap();
}

#[rt::test]
async fn a_browser_that_dies_ends_what_waited_for_it() {
    let dir = temp_dir("cdp-chromium-");
    for pipe in [false, true] {
        let Some(options) = options(&dir, pipe) else { return };
        let browser = launch(options).await.unwrap();
        let page = browser.new_page().await.unwrap();
        let told = Rc::new(RefCell::new(Vec::new()));
        let t = told.clone();
        browser.events().disconnected.once(move |_| t.borrow_mut().push("disconnected"));
        let disconnected = next(&browser.events().disconnected);
        let pending = page.evaluate("new Promise(() => {})");
        let session = page.create_cdp_session().await.unwrap();
        browser.process().unwrap().kill(rt::process::SIGKILL);
        disconnected.await;
        assert!(!browser.connected() && session.detached());
        assert_eq!(pending.await.unwrap_err().to_string(), "TargetCloseError: Protocol error (Runtime.evaluate): Target closed");
        assert!(browser.new_page().await.err().unwrap().is::<ConnectionClosedError>());
        assert_eq!(*told.borrow(), ["disconnected"]);
        browser.close().await.unwrap();
        // Nothing of puppeteer's own keeps them.
        rt::promise::after_microtasks(200).await;
        let (b, p) = (Rc::downgrade(&browser), Rc::downgrade(&page));
        drop((browser, page, session));
        assert!(p.upgrade().is_none(), "the page is let go");
        assert!(b.upgrade().is_none(), "the browser is let go");
    }
}
