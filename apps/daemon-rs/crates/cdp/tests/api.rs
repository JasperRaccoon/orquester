//! What is asked of the crate without a browser: its errors, its fakes, and a transport that misbehaves.
use cdp::testing::{FakeBrowser, FakeCDPSession, FakePage, FakeTransport, fake_frame};
use cdp::*;
use rt::{Error, Promise};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Answers what `connect` asks, and `new_page` nothing.
fn quiet() -> Rc<FakeTransport> {
    FakeTransport::new(|t, command| {
        if command["method"] == "Browser.close" || command["method"].as_str().unwrap().starts_with("Target.") {
            t.answer(&command, json!({ "browserContextIds": ["one"] }));
        }
        Ok(())
    })
}
fn over(transport: &Rc<FakeTransport>) -> ConnectOptions {
    ConnectOptions { transport: Some(transport.clone()), ..Default::default() }
}

#[rt::test]
async fn connect_wants_one_way_to_the_browser() {
    let wrong = "Error: Exactly one of browserWSEndpoint, browserURL, transport or channel must be passed to puppeteer.connect";
    let both = ConnectOptions { browser_ws_endpoint: Some("ws://127.0.0.1:1".into()), ..over(&quiet()) };
    for options in [ConnectOptions::default(), both] {
        assert_eq!(connect(options).await.err().unwrap().to_string(), wrong);
    }
    let nobody = ConnectOptions { browser_ws_endpoint: Some("ws://127.0.0.1:1/devtools/browser/x".into()), ..Default::default() };
    assert_eq!(connect(nobody).await.err().unwrap().message(), "connect ECONNREFUSED 127.0.0.1:1");
}

#[rt::test]
async fn a_transport_that_misbehaves() {
    let transport = FakeTransport::new(|t, command| {
        match command["method"].as_str().unwrap() {
            "Browser.getVersion" => return Err(Error::new("the pipe is full")),
            "Target.createTarget" => {
                // Nothing here is for anyone: they are ignored.
                t.message(&json!({ "id": 999, "result": {} }));
                t.message(&json!({ "id": command["id"], "sessionId": "nobody", "result": {} }));
                t.emit(Some("nobody"), "Page.loadEventFired", json!({}));
                t.message(&json!({ "id": command["id"], "error": { "code": -32000, "message": "No", "data": "really" } }));
            }
            _ => t.answer(&command, json!({})),
        }
        Ok(())
    });
    let browser = connect(over(&transport)).await.unwrap();
    assert_eq!(browser.version().await.unwrap_err().to_string(), "Error: the pipe is full");
    let refused = browser.new_page().await.err().unwrap();
    assert_eq!(refused.to_string(), "ProtocolError: Protocol error (Target.createTarget): No really");
    assert_eq!(refused.downcast_ref::<ProtocolError>().unwrap().original_message, "No");
    browser.close().await.unwrap();
    assert!(transport.closed(), "close disconnects");
}

#[rt::test]
async fn one_that_hangs_up() {
    let transport = quiet();
    let browser = connect(over(&transport)).await.unwrap();
    assert_eq!(browser.browser_contexts().iter().map(|c| c.id()).collect::<Vec<_>>(), [None, Some("one".into())]);
    let told = Rc::new(Cell::new(0));
    let t = told.clone();
    browser.events().disconnected.on(move |_| t.set(t.get() + 1));
    let version = browser.version();
    transport.hang_up();
    transport.hang_up();
    let error = version.await.unwrap_err();
    assert_eq!(error.to_string(), "TargetCloseError: Protocol error (Browser.getVersion): Target closed");
    assert!(error.is::<TargetCloseError>());
    assert_eq!((told.get(), browser.connected()), (1, false));
    browser.disconnect().await.unwrap();
    assert_eq!(told.get(), 1);
    let transport = FakeTransport::new(|t, _| {
        t.hang_up();
        Ok(())
    });
    let error = connect(over(&transport)).await.err().unwrap();
    assert_eq!(error.to_string(), "TargetCloseError: Protocol error (Target.getBrowserContexts): Target closed");
}

/// Messages that come in one go are handled one by one: what the first answered runs before the second is looked at.
#[rt::test]
async fn an_answer_is_acted_on_before_the_event_behind_it() {
    let transport = FakeTransport::new(|t, command| {
        let target = |url: &str| json!({ "targetInfo": { "targetId": "b", "type": "browser", "url": url, "attached": true } });
        if command["method"] == "Target.setDiscoverTargets" {
            t.emit(None, "Target.targetCreated", target(""));
        }
        t.answer(&command, json!({ "product": "Chrome/1" }));
        if command["method"] == "Browser.getVersion" {
            t.emit(None, "Target.targetInfoChanged", target("chrome://changed"));
        }
        Ok(())
    });
    let browser = connect(over(&transport)).await.unwrap();
    let order = Rc::new(RefCell::new(Vec::new()));
    let o = order.clone();
    browser.events().targetchanged.on(move |t| o.borrow_mut().push(t.url()));
    let changed = browser.wait_for_target(|t| t.url() == "chrome://changed", 0);
    let version = browser.version().await.unwrap();
    order.borrow_mut().push(version);
    changed.await.unwrap();
    assert_eq!(*order.borrow(), ["Chrome/1", "chrome://changed"]);
}

/// The daemon's own fakes (browsers-subscribe.test.ts), with these.
#[rt::test]
async fn fakes_stand_in_for_a_browser() {
    let cdp = FakeCDPSession::new(|method, _| match method {
        "Page.captureScreenshot" => Promise::resolved(Err(Error::new("Protocol error (Page.captureScreenshot): Not attached to an active page"))),
        _ => Promise::resolved(Ok(json!({ "currentIndex": 0, "entries": [{}] }))),
    });
    let c = cdp.clone();
    let browser = FakeBrowser::new("ws://127.0.0.1:1/devtools/browser/x", move |b| Promise::resolved(Ok(FakePage::new(b, c.clone()) as Rc<dyn Page>)));
    let browser: Rc<dyn Browser> = browser;
    let page = browser.new_page().await.unwrap();
    assert!(same(&page.browser(), &browser));
    let session = page.create_cdp_session().await.unwrap();
    let frames = Rc::new(RefCell::new(Vec::new()));
    let f = frames.clone();
    session.on("Page.screencastFrame", move |e| f.borrow_mut().push(e["data"].clone()));
    cdp.events().emit("Page.screencastFrame", &json!({ "data": "a" }));
    session.remove_all_listeners("Page.screencastFrame");
    cdp.events().emit("Page.screencastFrame", &json!({ "data": "b" }));
    assert_eq!(*frames.borrow(), ["a"]);
    assert!(session.send("Page.captureScreenshot", Value::Null).await.unwrap_err().message().contains("Not attached"));
    assert_eq!(session.send("Page.getNavigationHistory", Value::Null).await.unwrap()["currentIndex"], 0);
    assert_eq!(cdp.sent.borrow().len(), 2);
    let main = Rc::new(Cell::new(None));
    let (m, p) = (main.clone(), Rc::downgrade(&page));
    page.events().framenavigated.on(move |f| m.set(p.upgrade().and_then(|p| p.main_frame()).map(|main| same(&main, f))));
    page.events().framenavigated.emit(&fake_frame("about:srcdoc"));
    assert_eq!(main.get(), Some(false));
    page.events().framenavigated.emit(&page.main_frame().unwrap());
    assert_eq!(main.get(), Some(true));
    assert_eq!(page.evaluate("1").await.unwrap_err().to_string(), "TypeError: page.evaluate is not a function");
    page.close().await.unwrap();
    assert!(page.is_closed());
}
