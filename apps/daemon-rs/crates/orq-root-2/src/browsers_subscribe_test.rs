//! Port of apps/daemon/src/browsers-subscribe.test.ts: `subscribe` primes the canvas with one screenshot. A page still committing its
//! first navigation refuses it with "Not attached to an active page"; the tab is running and its screencast frames follow, so that
//! must not put the tab in error.
use super::{
    BrowserChrome, BrowserManager, BrowserManagerOptions, BrowserSink, RemoteChromeLaunchOptions, RemoteChromeLauncher,
};
use cdp::testing::{FakeBrowser, FakeCDPSession, FakePage};
use cdp::{Async, Browser, CDPSession, Frame, GoToOptions, HTTPResponse, NewDocumentScriptEvaluation, Page, PageEvents};
use orq_api_5::api_pkg::{BrowserNavAction, BrowserPickPayload, BrowserStateMessage, BrowserStatus, BrowserSummary, BrowserTouchKind, BrowserTouchPoint};
use rt::{Deferred, Promise};
use rt::json::Value;
use rt::stream::Bytes;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

type Screenshot = Rc<dyn Fn() -> rt::Result<Value>>;

/// A Chromium whose pages answer every CDP call but `Page.captureScreenshot`, which `screenshot` decides.
fn fake_chrome(screenshot: Screenshot) -> BrowserChrome {
    let browser = FakeBrowser::new("", move |browser| {
        let screenshot = screenshot.clone();
        let cdp = FakeCDPSession::new(move |method, _| {
            let answer = if method == "Page.captureScreenshot" { screenshot() } else { Ok(json!({ "currentIndex": 0, "entries": [{}] })) };
            Promise::resolved(answer)
        });
        let page: Rc<dyn Page> = FakePage::new(browser, cdp);
        Promise::resolved(Ok(page))
    });
    BrowserChrome {
        browser,
        sandboxed: true,
        debug_port: 1,
        trusted_devtools: false,
        close: Rc::new(|| Promise::resolved(())),
        lost_reason: None,
    }
}

/// A Chromium whose one page is `cdp`'s, and that page once it is open.
fn one_page_chrome(cdp: Rc<FakeCDPSession>) -> (BrowserChrome, Rc<RefCell<Option<Rc<FakePage>>>>) {
    let opened = Rc::new(RefCell::new(None));
    let page = opened.clone();
    let browser = FakeBrowser::new("", move |browser| {
        let made = FakePage::new(browser, cdp.clone());
        page.replace(Some(made.clone()));
        let made: Rc<dyn Page> = made;
        Promise::resolved(Ok(made))
    });
    (BrowserChrome { browser, ..fake_chrome(Rc::new(|| Ok(Value::Null))) }, opened)
}

fn manager_with(dir: &TempDir, launcher: Rc<dyn RemoteChromeLauncher>) -> Rc<BrowserManager> {
    BrowserManager::new(BrowserManagerOptions {
        index_file: dir.join("browsers.json"),
        profiles_dir: dir.join("profiles"),
        resolve_chromium: Rc::new(|| None),
        remote_chrome: Some(Rc::new(move |_| Some(launcher.clone()))),
    })
}

#[derive(Default)]
struct Sink {
    states: RefCell<Vec<BrowserStateMessage>>,
    frames: RefCell<Vec<Bytes>>,
}
impl BrowserSink for Sink {
    fn on_frame(&self, jpeg: &Bytes) {
        self.frames.borrow_mut().push(jpeg.clone());
    }
    fn on_state(&self, state: &BrowserStateMessage) {
        self.states.borrow_mut().push(state.clone());
    }
    fn on_picked(&self, _: &BrowserPickPayload) {}
    fn on_end(&self) {}
}

async fn subscribe_once(screenshot: impl Fn() -> rt::Result<Value> + 'static) -> (BrowserSummary, Rc<Sink>) {
    let dir = temp_dir("orq-browsers-sub-");
    let manager = manager_with(&dir, Rc::new(Launched(fake_chrome(Rc::new(screenshot)))));
    let tab = manager.create("/ws/acme/app", None).await.unwrap();
    let sink = Rc::new(Sink::default());
    manager.subscribe(&tab.id, sink.clone()).await.unwrap().off();
    (manager.get(&tab.id).unwrap(), sink)
}

/// a priming screenshot refused mid-navigation leaves the tab running, with no error
#[rt::test]
async fn refused_priming_screenshot_leaves_the_tab_running() {
    let refused = || Err(rt::Error::new("Protocol error (Page.captureScreenshot): Not attached to an active page"));
    let (tab, sink) = subscribe_once(refused).await;
    assert_eq!(tab.status, BrowserStatus::Running);
    assert_eq!(tab.error_message, None);
    assert_eq!(sink.states.borrow().iter().map(|state| state.status).collect::<Vec<_>>(), [BrowserStatus::Running]);
    assert_eq!(sink.frames.borrow().len(), 0);
}

/// a priming screenshot that works is the first frame
#[rt::test]
async fn working_priming_screenshot_is_the_first_frame() {
    let (tab, sink) = subscribe_once(|| Ok(json!({ "data": rt::base64::encode("jpeg") }))).await;
    assert_eq!(tab.status, BrowserStatus::Running);
    assert_eq!(*sink.frames.borrow(), [&b"jpeg"[..]]);
}

/// A page whose navigations never commit.
struct Committing(Rc<FakePage>);
impl Page for Committing {
    fn events(&self) -> &PageEvents {
        self.0.events()
    }
    fn browser(&self) -> Rc<dyn Browser> {
        self.0.browser()
    }
    fn main_frame(&self) -> Option<Rc<Frame>> {
        self.0.main_frame()
    }
    fn create_cdp_session(&self) -> Async<Rc<dyn CDPSession>> {
        self.0.create_cdp_session()
    }
    fn evaluate_on_new_document(&self, source: &str) -> Async<NewDocumentScriptEvaluation> {
        self.0.evaluate_on_new_document(source)
    }
    fn goto(&self, _: &str, _: GoToOptions) -> Async<Option<HTTPResponse>> {
        Deferred::new().promise()
    }
}

/// Not in TS: Chrome may leave a screenshot asked for as the first navigation starts unanswered for good, so none is asked for.
#[rt::test]
async fn no_priming_screenshot_before_the_first_navigation_commits() {
    let dir = temp_dir("orq-browsers-sub-");
    let cdp = FakeCDPSession::new(|_, _| Promise::resolved(Ok(json!({}))));
    let session = cdp.clone();
    let browser = FakeBrowser::new("", move |browser| {
        let page: Rc<dyn Page> = Rc::new(Committing(FakePage::new(browser, session.clone())));
        Promise::resolved(Ok(page))
    });
    let chrome = BrowserChrome { browser, ..fake_chrome(Rc::new(|| Ok(Value::Null))) };
    let manager = manager_with(&dir, Rc::new(Launched(chrome)));
    let tab = manager.create("/ws/acme/app", Some("http://localhost:3000/")).await.unwrap();
    manager.subscribe(&tab.id, Rc::new(Sink::default())).await.unwrap();
    let sent: Vec<_> = cdp.sent.borrow().iter().map(|(method, _)| method.clone()).collect();
    assert!(sent.iter().any(|method| method == "Page.startScreencast"));
    assert!(!sent.iter().any(|method| method == "Page.captureScreenshot"));
}

struct Launched(BrowserChrome);
#[async_trait::async_trait(?Send)]
impl RemoteChromeLauncher for Launched {
    async fn launch(&self, _: RemoteChromeLaunchOptions) -> rt::Result<BrowserChrome> {
        Ok(self.0.clone())
    }
}

fn jpeg_shot() -> Value {
    json!({ "data": rt::base64::encode("jpeg") })
}

/// a viewer that comes back while the screencast is stopping gets its frames
#[rt::test]
async fn a_viewer_back_while_the_screencast_stops_gets_its_frames() {
    let dir = temp_dir("orq-browsers-sub-");
    let stopped: Deferred<rt::Result<Value>> = Deferred::new();
    let stopping = stopped.clone();
    let cdp = FakeCDPSession::new(move |method, _| match method {
        "Page.stopScreencast" => stopping.promise(),
        "Page.captureScreenshot" => Promise::resolved(Ok(jpeg_shot())),
        _ => Promise::resolved(Ok(json!({}))),
    });
    let manager = manager_with(&dir, Rc::new(Launched(one_page_chrome(cdp.clone()).0)));
    let tab = manager.create("/ws/acme/app", None).await.unwrap();
    manager.subscribe(&tab.id, Rc::new(Sink::default())).await.unwrap().off();
    let back = Rc::new(Sink::default());
    let _watching = manager.subscribe(&tab.id, back.clone()).await.unwrap();
    stopped.resolve(Ok(Value::Null));
    rt::promise::after_microtasks(8).await;
    cdp.events().emit("Page.screencastFrame", &json!({ "sessionId": 1, "data": rt::base64::encode("frame") }));
    assert_eq!(*back.frames.borrow(), [&b"jpeg"[..], b"frame"]);
}

/// a tab closed while its Chromium starts leaves no page and is not updated again
#[rt::test]
async fn a_tab_closed_while_its_chromium_starts_leaves_nothing() {
    let dir = temp_dir("orq-browsers-sub-");
    let (chrome, opened) = one_page_chrome(FakeCDPSession::new(|_, _| Promise::resolved(Ok(jpeg_shot()))));
    let launched = Deferred::new();
    let manager = manager_with(&dir, Rc::new(Launching(launched.promise())));
    let closing = manager.create("/ws/acme/app", None).await.unwrap();
    manager.create("/ws/acme/app", None).await.unwrap();
    let sink = Rc::new(Sink::default());
    let subscribed = {
        let (manager, id, sink) = (manager.clone(), closing.id.clone(), sink.clone());
        rt::spawn(async move { drop(manager.subscribe(&id, sink).await) })
    };
    manager.close(&closing.id).await.unwrap();
    let updates = Rc::new(RefCell::new(0));
    let count = updates.clone();
    let _updated = manager.lifecycle.updated.on(move |_| *count.borrow_mut() += 1);
    launched.resolve(Ok(chrome));
    subscribed.await;
    assert_eq!(*updates.borrow(), 0);
    assert!(opened.borrow().as_ref().is_some_and(|page| page.is_closed()));
    assert!(sink.states.borrow().is_empty());
}

/// goto takes a typed host:port for an address, not a URL scheme
#[rt::test]
async fn goto_takes_a_typed_host_and_port_for_an_address() {
    let dir = temp_dir("orq-browsers-sub-");
    let (chrome, opened) = one_page_chrome(FakeCDPSession::new(|_, _| Promise::resolved(Ok(json!({})))));
    let manager = manager_with(&dir, Rc::new(Launched(chrome)));
    let tab = manager.create("/ws/acme/app", None).await.unwrap();
    for url in ["localhost:5173", "myhost:8080/path", "example.com", "https://example.com:8443/", "data:text/html,hi"] {
        manager.navigate(&tab.id, BrowserNavAction::Goto, Some(url)).await.unwrap();
    }
    let page = opened.borrow().clone().unwrap();
    let visited = ["http://localhost:5173", "http://myhost:8080/path", "http://example.com", "https://example.com:8443/", "data:text/html,hi"];
    assert_eq!(*page.visited.borrow(), visited);
}

/// a page loads once what it needs to be reachable is ready, a typed address and a kept one
#[rt::test]
async fn a_page_loads_once_what_it_needs_is_ready() {
    let dir = temp_dir("orq-browsers-sub-");
    let (chrome, opened) = one_page_chrome(FakeCDPSession::new(|_, _| Promise::resolved(Ok(json!({})))));
    let manager = manager_with(&dir, Rc::new(Launched(chrome)));
    // What was asked for, with how many pages had been visited once it was ready.
    let ready: Rc<RefCell<Vec<(String, String, usize)>>> = Rc::default();
    let (told, pages) = (ready.clone(), opened.clone());
    manager.set_before_load(Some(Rc::new(move |project_path, url| {
        let (told, pages, project_path, url) = (told.clone(), pages.clone(), project_path.to_owned(), url.to_owned());
        rt::spawn(async move {
            rt::promise::after_microtasks(8).await;
            let visited = pages.borrow().as_ref().map_or(0, |page| page.visited.borrow().len());
            told.borrow_mut().push((project_path, url.clone(), visited));
            Ok(url)
        })
    })));
    let tab = manager.create("/ws/acme/app", Some("http://localhost:3000/")).await.unwrap();
    manager.navigate(&tab.id, BrowserNavAction::Goto, Some("localhost:5173")).await.unwrap();
    let asked = |url: &str, visited| ("/ws/acme/app".to_owned(), url.to_owned(), visited);
    assert_eq!(*ready.borrow(), [asked("http://localhost:3000/", 0), asked("http://localhost:5173", 1)]);
    let page = opened.borrow().clone().unwrap();
    assert_eq!(*page.visited.borrow(), ["http://localhost:3000/", "http://localhost:5173"]);
}

/// a tab whose page could not load keeps the address asked for
#[rt::test]
async fn a_tab_whose_page_could_not_load_keeps_the_address_asked_for() {
    let dir = temp_dir("orq-browsers-sub-");
    let history: Rc<RefCell<Option<Value>>> = Rc::default();
    let answer = history.clone();
    let (chrome, opened) = one_page_chrome(FakeCDPSession::new(move |method, _| {
        let between = || rt::Error::new("Protocol error (Page.getNavigationHistory): Not attached to an active page");
        Promise::resolved(if method == "Page.getNavigationHistory" { answer.borrow().clone().ok_or_else(between) } else { Ok(json!({})) })
    }));
    let manager = manager_with(&dir, Rc::new(Launched(chrome)));
    let tab = manager.create("/ws/acme/app", Some("http://localhost:3000/")).await.unwrap();
    manager.navigate(&tab.id, BrowserNavAction::Goto, Some("localhost:5173")).await.unwrap();
    assert_eq!(manager.get(&tab.id).unwrap().url, "http://localhost:3000/", "between documents");
    opened.borrow().as_ref().unwrap().set_url("chrome-error://chromewebdata/");
    history.replace(Some(json!({ "currentIndex": 1, "entries": [{ "url": "http://localhost:3000/" }, { "url": "http://localhost:5173/" }] })));
    manager.navigate(&tab.id, BrowserNavAction::Goto, Some("localhost:5173")).await.unwrap();
    assert_eq!(manager.get(&tab.id).unwrap().url, "http://localhost:5173/");
}

/// a tab whose address cannot be reached loads nothing and says why, until it can be
#[rt::test]
async fn a_tab_whose_address_cannot_be_reached_loads_nothing_and_says_why() {
    let dir = temp_dir("orq-browsers-sub-");
    let (chrome, opened) = one_page_chrome(FakeCDPSession::new(|_, _| Promise::resolved(Ok(jpeg_shot()))));
    let manager = manager_with(&dir, Rc::new(Launched(chrome)));
    let away = Rc::new(Cell::new(true));
    let gone = away.clone();
    manager.set_before_load(Some(Rc::new(move |_, url| {
        let refused = gone.get() && url.starts_with("http://localhost");
        let error = || rt::Error::new("The project's box is not connected.");
        Promise::resolved(if refused { Err(error()) } else { Ok(url.replace("localhost:3000", "localhost:50000")) })
    })));
    let id = manager.create("/ws/acme/app", Some("http://localhost:3000/")).await.unwrap().id;
    let sink = Rc::new(Sink::default());
    let _watching = manager.subscribe(&id, sink.clone()).await.unwrap();
    let refused = manager.get(&id).unwrap();
    assert_eq!((refused.status, refused.url.as_str()), (BrowserStatus::Error, "http://localhost:3000/"));
    assert_eq!(refused.error_message.as_deref(), Some("The project's box is not connected."));
    assert_eq!(sink.states.borrow().last().unwrap().status, BrowserStatus::Error);
    // Another address still opens, and one refused then keeps what was asked for.
    manager.navigate(&id, BrowserNavAction::Goto, Some("https://example.com/")).await.unwrap();
    assert_eq!(manager.get(&id).unwrap().status, BrowserStatus::Running);
    manager.navigate(&id, BrowserNavAction::Goto, Some("localhost:3000")).await.unwrap();
    let refused = manager.get(&id).unwrap();
    assert_eq!((refused.status, refused.url.as_str()), (BrowserStatus::Error, "http://localhost:3000"));
    let page = opened.borrow().clone().unwrap();
    assert_eq!(*page.visited.borrow(), ["https://example.com/"]);
    // Back is the page behind it.
    page.set_url("https://example.com/");
    manager.navigate(&id, BrowserNavAction::Goto, Some("localhost:3000")).await.unwrap();
    assert!(sink.states.borrow().last().unwrap().can_go_back);
    manager.navigate(&id, BrowserNavAction::Back, None).await.unwrap();
    let back = manager.get(&id).unwrap();
    assert_eq!((back.status, back.url.as_str()), (BrowserStatus::Running, "https://example.com/"));
    manager.navigate(&id, BrowserNavAction::Goto, Some("localhost:3000")).await.unwrap();

    away.set(false);
    manager.retry_failed_load(&id, "http://localhost:3000").await.unwrap();
    let back = manager.get(&id).unwrap();
    assert_eq!((back.status, back.error_message), (BrowserStatus::Running, None));
    assert_eq!(*page.visited.borrow(), ["https://example.com/", "http://localhost:50000"]);
}

/// a failed load is retried only while the tab still shows it
#[rt::test]
async fn a_failed_load_is_retried_only_while_the_tab_still_shows_it() {
    let dir = temp_dir("orq-browsers-sub-");
    let history = json!({ "currentIndex": 0, "entries": [{ "url": "http://localhost:4000/" }] });
    let (chrome, opened) = one_page_chrome(FakeCDPSession::new(move |_, _| Promise::resolved(Ok(history.clone()))));
    let manager = manager_with(&dir, Rc::new(Launched(chrome)));
    let id = manager.create("/ws/acme/app", None).await.unwrap().id;
    manager.navigate(&id, BrowserNavAction::Goto, Some("http://localhost:4000/")).await.unwrap();
    let page = opened.borrow().clone().unwrap();
    page.set_url("chrome-error://chromewebdata/");
    manager.navigate(&id, BrowserNavAction::Goto, Some("http://localhost:4000/")).await.unwrap();
    manager.retry_failed_load(&id, "http://localhost:4000/").await.unwrap();
    assert_eq!(page.visited.borrow().len(), 3);
    manager.retry_failed_load(&id, "http://localhost:4001/").await.unwrap();
    page.set_url("http://localhost:4000/");
    manager.retry_failed_load(&id, "http://localhost:4000/").await.unwrap();
    assert_eq!(page.visited.borrow().len(), 3, "another address, or a page that loaded");
}

/// a tab a link took to an address as it is loads what is found for it, unless it was refused
#[rt::test]
async fn a_tab_a_link_took_to_an_address_loads_what_is_found_for_it() {
    let dir = temp_dir("orq-browsers-sub-");
    let linked = "http://localhost:3000/";
    let history = json!({ "currentIndex": 0, "entries": [{ "url": linked }] });
    let (chrome, opened) = one_page_chrome(FakeCDPSession::new(move |_, _| Promise::resolved(Ok(history.clone()))));
    let manager = manager_with(&dir, Rc::new(Launched(chrome)));
    let away = Rc::new(Cell::new(false));
    let is_away = away.clone();
    manager.set_before_load(Some(Rc::new(move |_, url| {
        Promise::resolved(if is_away.get() {
            Err(rt::Error::new("The project's box is not connected."))
        } else {
            Ok(url.replace("localhost:3000", "localhost:50000"))
        })
    })));
    let id = manager.create("/ws/acme/app", None).await.unwrap().id;
    let _watching = manager.subscribe(&id, Rc::new(Sink::default())).await.unwrap();
    // The page went there by itself: the record follows it.
    let page = opened.borrow().clone().unwrap();
    page.set_url(linked);
    manager.navigate(&id, BrowserNavAction::Forward, None).await.unwrap();
    assert_eq!(manager.get(&id).unwrap().url, linked);
    manager.replace_load(&id, "http://localhost:4000/").await.unwrap();
    assert!(page.visited.borrow().is_empty());
    manager.replace_load(&id, linked).await.unwrap();
    assert_eq!(*page.visited.borrow(), ["http://localhost:50000/"]);
    // What answered there is not a page the browser can show.
    page.set_url("chrome-error://chromewebdata/");
    manager.replace_load(&id, linked).await.unwrap();
    assert_eq!(page.visited.borrow().len(), 2);
    page.set_url(linked);
    away.set(true);
    manager.replace_load(&id, linked).await.unwrap();
    assert_eq!(manager.get(&id).unwrap().status, BrowserStatus::Error);
    away.set(false);
    manager.replace_load(&id, linked).await.unwrap();
    assert_eq!(page.visited.borrow().len(), 2, "a refused address waits for retry_failed_load");
}

/// an address that can be reached while its page is still being made is loaded
#[rt::test]
async fn an_address_that_can_be_reached_while_its_page_is_still_being_made_is_loaded() {
    let dir = temp_dir("orq-browsers-sub-");
    let (chrome, opened) = one_page_chrome(FakeCDPSession::new(|_, _| Promise::resolved(Ok(jpeg_shot()))));
    let manager = manager_with(&dir, Rc::new(Launched(chrome)));
    let id = manager.create("/ws/acme/app", Some("http://localhost:3000/")).await.unwrap().id;
    let retried: Rc<RefCell<Option<Promise<rt::Result<()>>>>> = Rc::default();
    let (weak, tab, retry) = (Rc::downgrade(&manager), id.clone(), retried.clone());
    manager.set_before_load(Some(Rc::new(move |_, url| {
        if retry.borrow().is_some() {
            return Promise::resolved(Ok(url.to_owned()));
        }
        let (manager, tab, url) = (weak.upgrade().unwrap(), tab.clone(), url.to_owned());
        retry.replace(Some(rt::spawn(async move { manager.retry_failed_load(&tab, &url).await })));
        Promise::resolved(Err(rt::Error::new("The project's box is not connected.")))
    })));
    let _watching = manager.subscribe(&id, Rc::new(Sink::default())).await.unwrap();
    let retried = retried.borrow().clone().unwrap();
    retried.await.unwrap();
    assert_eq!(manager.get(&id).unwrap().status, BrowserStatus::Running);
    assert_eq!(*opened.borrow().clone().unwrap().visited.borrow(), ["http://localhost:3000/"]);
}

/// a viewer sees the page a Relaunch makes
#[rt::test]
async fn a_viewer_sees_the_page_a_relaunch_makes() {
    let dir = temp_dir("orq-browsers-sub-");
    let cdp = FakeCDPSession::new(|_, _| Promise::resolved(Ok(jpeg_shot())));
    let manager = manager_with(&dir, Rc::new(SecondTry { chrome: one_page_chrome(cdp.clone()).0, failed: Cell::new(false) }));
    let id = manager.create("/ws/acme/app", None).await.unwrap().id;
    let _watching = manager.subscribe(&id, Rc::new(Sink::default())).await.unwrap();
    manager.navigate(&id, BrowserNavAction::Reload, None).await.unwrap();
    assert_eq!(cdp.sent.borrow().iter().filter(|(method, _)| method == "Page.startScreencast").count(), 1);
}

/// Launches `chrome`, but not at the first try.
struct SecondTry {
    chrome: BrowserChrome,
    failed: Cell<bool>,
}
#[async_trait::async_trait(?Send)]
impl RemoteChromeLauncher for SecondTry {
    async fn launch(&self, _: RemoteChromeLaunchOptions) -> rt::Result<BrowserChrome> {
        if self.failed.replace(true) { Ok(self.chrome.clone()) } else { Err(rt::Error::new("no memory")) }
    }
}

/// a cancelled touch reaches the page as a cancel, not as a tap
#[rt::test]
async fn a_cancelled_touch_reaches_the_page_as_a_cancel() {
    let dir = temp_dir("orq-browsers-sub-");
    let cdp = FakeCDPSession::new(|_, _| Promise::resolved(Ok(jpeg_shot())));
    let manager = manager_with(&dir, Rc::new(Launched(one_page_chrome(cdp.clone()).0)));
    let tab = manager.create("/ws/acme/app", None).await.unwrap();
    let _watching = manager.subscribe(&tab.id, Rc::new(Sink::default())).await.unwrap();
    manager.dispatch_touch(&tab.id, BrowserTouchKind::Start, &[BrowserTouchPoint { x: 3.0, y: 4.0 }]);
    manager.dispatch_touch(&tab.id, BrowserTouchKind::Cancel, &[]);
    rt::promise::after_microtasks(8).await;
    let touches: Vec<_> = cdp.sent.borrow().iter().filter(|(method, _)| method == "Input.dispatchTouchEvent").map(|(_, params)| params.clone()).collect();
    let start = json!({ "type": "touchStart", "touchPoints": [{ "x": 3.0, "y": 4.0 }] });
    assert_eq!(touches, [start, json!({ "type": "touchCancel", "touchPoints": [] })]);
}

/// Launches the Chromium of `self.0`, once it settles.
struct Launching(Promise<rt::Result<BrowserChrome>>);
#[async_trait::async_trait(?Send)]
impl RemoteChromeLauncher for Launching {
    async fn launch(&self, _: RemoteChromeLaunchOptions) -> rt::Result<BrowserChrome> {
        self.0.clone().await
    }
}
