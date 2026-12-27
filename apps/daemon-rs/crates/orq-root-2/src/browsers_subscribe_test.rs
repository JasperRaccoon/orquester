//! Port of apps/daemon/src/browsers-subscribe.test.ts: `subscribe` primes the canvas with one screenshot. A page still committing its
//! first navigation refuses it with "Not attached to an active page"; the tab is running and its screencast frames follow, so that
//! must not put the tab in error.
use super::{
    BrowserChrome, BrowserManager, BrowserManagerOptions, BrowserSink, RemoteChromeLaunchOptions, RemoteChromeLauncher,
};
use cdp::testing::{FakeBrowser, FakeCDPSession, FakePage};
use cdp::{Async, Browser, CDPSession, Frame, GoToOptions, HTTPResponse, NewDocumentScriptEvaluation, Page, PageEvents};
use orq_api_5::api_pkg::{BrowserPickPayload, BrowserStateMessage, BrowserStatus, BrowserSummary};
use rt::Promise;
use rt::json::Value;
use rt::stream::Bytes;
use rt::testing::temp_dir;
use serde_json::json;
use std::cell::RefCell;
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

struct FakeLauncher(Screenshot);
#[async_trait::async_trait(?Send)]
impl RemoteChromeLauncher for FakeLauncher {
    async fn launch(&self, _: RemoteChromeLaunchOptions) -> rt::Result<BrowserChrome> {
        Ok(fake_chrome(self.0.clone()))
    }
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
    let launcher: Rc<dyn RemoteChromeLauncher> = Rc::new(FakeLauncher(Rc::new(screenshot)));
    let manager = BrowserManager::new(BrowserManagerOptions {
        index_file: dir.join("browsers.json"),
        profiles_dir: dir.join("profiles"),
        resolve_chromium: Rc::new(|| None),
        remote_chrome: Some(Rc::new(move |_| Some(launcher.clone()))),
    });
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
        rt::Deferred::new().promise()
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
    let launcher: Rc<dyn RemoteChromeLauncher> = Rc::new(Launched(chrome));
    let manager = BrowserManager::new(BrowserManagerOptions {
        index_file: dir.join("browsers.json"),
        profiles_dir: dir.join("profiles"),
        resolve_chromium: Rc::new(|| None),
        remote_chrome: Some(Rc::new(move |_| Some(launcher.clone()))),
    });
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
