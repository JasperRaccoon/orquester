//! The steps of tests/oracle/sessions.mjs, against the Chromium it recorded: the same commands have to go out in the same
//! order, and the same has to come of what it answered.
use cdp::testing::FakeTransport;
use cdp::*;
use rt::{Error, Result};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// The recorded side of the conversation.
struct Recording {
    transcript: Vec<Value>,
    expected_log: Value,
    /// Up to here it was played.
    at: Cell<usize>,
    /// Commands that came before their turn, from the transcript's place of theirs.
    early: RefCell<HashMap<usize, i64>>,
    /// Recorded id → ours.
    ids: RefCell<HashMap<i64, i64>>,
    log: RefCell<Map<String, Value>>,
}
impl Recording {
    fn load(name: &str) -> Rc<Self> {
        let mut golden = rt::json::parse(&std::fs::read_to_string(format!("{}/tests/golden/{name}.json", env!("CARGO_MANIFEST_DIR"))).unwrap()).unwrap();
        let Value::Array(transcript) = golden["transcript"].take() else { panic!() };
        Rc::new(Self {
            transcript,
            expected_log: golden["log"].take(),
            at: Cell::new(0),
            early: RefCell::default(),
            ids: RefCell::default(),
            log: RefCell::default(),
        })
    }
    fn transport(self: &Rc<Self>) -> Rc<FakeTransport> {
        let own = self.clone();
        FakeTransport::new(move |transport, command| {
            own.command(&command);
            own.play(transport);
            Ok(())
        })
    }
    /// Finds the command where the recording has it: next, or a little later when something else came of the same event.
    fn command(&self, command: &Value) {
        let without_id = |c: &Value| {
            let mut params = c.get("params").cloned();
            // puppeteer's own functions are indented as its compiler left them.
            if let Some(Value::String(f)) = params.as_mut().and_then(|p| p.get_mut("functionDeclaration")) {
                *f = f.split_whitespace().collect::<Vec<_>>().join(" ");
            }
            (c["method"].clone(), params, c.get("sessionId").cloned())
        };
        let wanted = without_id(command);
        let ours = command["id"].as_i64().unwrap();
        let open = |i: &usize| !self.early.borrow().contains_key(i);
        let next = (self.at.get()..self.transcript.len()).filter(|i| self.transcript[*i].get("o").is_some()).filter(open);
        let next: Vec<usize> = next.take(12).collect();
        let found = next.iter().find(|i| without_id(&self.transcript[**i]["o"]) == wanted);
        let Some(found) = found else {
            let next: Vec<String> = next.iter().take(4).map(|i| format!("{i}: {}", self.transcript[*i]["o"])).collect();
            panic!("not in the recording: {command}\nwhich is at {} with\n{}", self.at.get(), next.join("\n"));
        };
        assert_eq!(found, &next[0], "out of order: {command}\nbefore {}", self.transcript[next[0]]["o"]);
        self.early.borrow_mut().insert(*found, ours);
        self.ids.borrow_mut().insert(self.transcript[*found]["o"]["id"].as_i64().unwrap(), ours);
    }
    /// Says what comes next, up to a command that was not sent yet.
    fn play(&self, transport: &FakeTransport) {
        while let Some(entry) = self.transcript.get(self.at.get()) {
            if entry.get("o").is_some() && self.early.borrow_mut().remove(&self.at.get()).is_none() {
                return;
            }
            self.at.set(self.at.get() + 1);
            if entry.get("c").is_some() {
                transport.hang_up();
            } else if let Some(message) = entry.get("i") {
                let mut message = message.clone();
                if let Some(id) = message.get("id").and_then(Value::as_i64) {
                    message["id"] = self.ids.borrow()[&id].into();
                }
                transport.message(&message);
            }
        }
    }
    fn note(&self, kind: &str, value: Value) {
        let mut log = self.log.borrow_mut();
        log.entry(kind).or_insert_with(|| json!([])).as_array_mut().unwrap().push(value);
    }
    fn step<T: Shown>(&self, what: &str, result: Result<T>) {
        self.note("steps", json!({ (what): result.map_or_else(|e| failure(&e), |v| v.shown()) }));
    }
    fn check(&self) {
        let log = self.log.borrow();
        for (kind, expected) in self.expected_log.as_object().unwrap() {
            let expected = expected.as_array().unwrap();
            let ours = log.get(kind).and_then(Value::as_array).cloned().unwrap_or_default();
            for (i, (a, b)) in ours.iter().zip(expected).enumerate() {
                assert_eq!(a, b, "{kind} {i}");
            }
            assert_eq!(ours.len(), expected.len(), "{kind}: {ours:?}\n{expected:?}");
        }
        assert_eq!(log.len(), self.expected_log.as_object().unwrap().len(), "{:?}", log.keys());
        assert_eq!(self.at.get(), self.transcript.len(), "all of it was played");
    }
}
fn failure(e: &Error) -> Value {
    if let Some(thrown) = e.downcast_ref::<ThrownValue>() {
        return json!({ "thrown": thrown.0.shown() });
    }
    let class = if e.is::<ProtocolError>() {
        "ProtocolError"
    } else if e.is::<TargetCloseError>() {
        "TargetCloseError"
    } else if e.is::<ConnectionClosedError>() {
        "ConnectionClosedError"
    } else if e.is::<TimeoutError>() {
        "TimeoutError"
    } else {
        "Error"
    };
    json!({ "error": e.to_string(), "class": class })
}
trait Shown {
    fn shown(&self) -> Value;
}
impl Shown for () {
    fn shown(&self) -> Value {
        "undefined".into()
    }
}
impl Shown for String {
    fn shown(&self) -> Value {
        self.as_str().into()
    }
}
impl Shown for Value {
    fn shown(&self) -> Value {
        self.clone()
    }
}
impl Shown for JsValue {
    fn shown(&self) -> Value {
        match self {
            JsValue::Json(v) => v.clone(),
            JsValue::BigInt(digits) => format!("{digits}n").into(),
            JsValue::Number(n) if *n == 0.0 => "-0".into(),
            other => other.to_string().into(),
        }
    }
}
impl Shown for Option<HTTPResponse> {
    fn shown(&self) -> Value {
        let Some(r) = self else { return Value::Null };
        json!({ "url": r.url(), "status": r.status(), "text": r.status_text(), "ok": r.ok(), "type": r.headers().get("content-type") })
    }
}
fn listen(page: &Rc<dyn Page>, r: &Rc<Recording>) {
    let e = page.events();
    let (own, p) = (r.clone(), Rc::downgrade(page));
    e.framenavigated.on(move |f| {
        let main = p.upgrade().and_then(|p| p.main_frame()).is_some_and(|m| Rc::ptr_eq(&m, f));
        own.note("pages", json!(["framenavigated", f.url(), main]));
    });
    let (own, p) = (r.clone(), Rc::downgrade(page));
    e.frameattached.on(move |f| {
        let of_main = f.parent_frame().zip(p.upgrade().and_then(|p| p.main_frame())).is_some_and(|(a, b)| Rc::ptr_eq(&a, &b));
        own.note("pages", json!(["frameattached", of_main]));
    });
    let own = r.clone();
    e.framedetached.on(move |f| own.note("pages", json!(["framedetached", f.url(), f.detached()])));
    let own = r.clone();
    e.domcontentloaded.on(move |_| own.note("pages", json!(["domcontentloaded"])));
    let own = r.clone();
    e.load.on(move |_| own.note("pages", json!(["load"])));
    let (own, p) = (r.clone(), Rc::downgrade(page));
    e.close.on(move |_| own.note("pages", json!(["close", p.upgrade().is_some_and(|p| p.is_closed())])));
}
fn html(body: &str, title: &str) -> String {
    format!("<!doctype html><title>{title}</title><body>{body}</body>")
}
fn wait(wait_until: PuppeteerLifeCycleEvent) -> WaitForOptions {
    WaitForOptions { wait_until: vec![wait_until], ..Default::default() }
}
use PuppeteerLifeCycleEvent::{DomContentLoaded, Load};

#[rt::test]
async fn tabs() {
    let r = Recording::load("tabs");
    let options = ConnectOptions { transport: Some(r.transport()), default_viewport: None, protocol_timeout: Some(60_000), ..Default::default() };
    let browser = connect(options).await.unwrap();
    let (own, b) = (r.clone(), Rc::downgrade(&browser));
    browser.events().disconnected.once(move |_| own.note("browser", json!(["disconnected", b.upgrade().unwrap().connected()])));
    let e = browser.events();
    for (name, emitter) in [("targetcreated", &e.targetcreated), ("targetchanged", &e.targetchanged), ("targetdestroyed", &e.targetdestroyed)] {
        let own = r.clone();
        emitter.on(move |t| own.note("browser", json!([name, t.target_type().as_str(), t.url()])));
    }
    r.note("steps", json!({ "endpoint": browser.ws_endpoint(), "connected": browser.connected() }));
    let probe = browser.new_page().await.unwrap();
    probe.close().await.unwrap();
    r.note("steps", json!({ "probe": probe.is_closed() }));

    let page = browser.new_page().await.unwrap();
    listen(&page, &r);
    let frame = page.main_frame().unwrap().url();
    r.note("steps", json!({ "same": same(&page.browser(), &browser), "url": page.url(), "closed": page.is_closed(), "frame": frame }));
    let cdp = page.create_cdp_session().await.unwrap();
    let own = r.clone();
    cdp.on("Runtime.bindingCalled", move |e| own.note("bindings", json!([e["name"], e["payload"]])));
    cdp.send("Runtime.enable", Value::Null).await.unwrap();
    cdp.send("Runtime.addBinding", json!({ "name": "told" })).await.unwrap();
    let script = page.evaluate_on_new_document("window.early = 7; told(`at ${location.href.slice(0, 20)}`)").await.unwrap();
    r.note("steps", json!({ "script": { "identifier": script.identifier } }));
    let data = |html: String| format!("data:text/html;charset=utf-8,{}", rt::uri::encode_uri_component(&html));
    let one = data(html("one<a id=x>x</a>", "Uno ñ 😀"));
    let two = data(html("two", "Dos"));
    let goto = |url: &str, wait_until: Vec<PuppeteerLifeCycleEvent>| page.goto(url, GoToOptions { wait_until, timeout: Some(30_000), ..Default::default() });
    r.step("goto", goto(&one, vec![DomContentLoaded]).await);
    r.step("title", page.title().await);
    r.step("url", Ok(page.url()));
    r.step("early", page.evaluate("window.early").await);
    r.step("back too far", async {
        page.go_back(Default::default()).await?;
        page.go_back(Default::default()).await?;
        page.go_back(Default::default()).await
    }.await);
    r.step("goto again", goto(&one, vec![Load, DomContentLoaded]).await);
    r.step("goto two", goto(&two, vec![]).await);
    r.step("back", page.go_back(wait(DomContentLoaded)).await);
    r.step("title back", page.title().await);
    r.step("forward", page.go_forward(wait(DomContentLoaded)).await);
    r.step("forward too far", page.go_forward(Default::default()).await);
    page.remove_script_to_evaluate_on_new_document(&script.identifier).await.unwrap();
    r.step("remove twice", page.remove_script_to_evaluate_on_new_document(&script.identifier).await);
    r.step("reload", page.reload(wait(DomContentLoaded)).await);
    r.step("late", page.evaluate("window.early").await);
    r.step("fragment", goto(&format!("{two}#there"), vec![]).await);
    r.step("url with fragment", Ok(page.url()));
    r.step("invalid", goto("nothing at all", vec![]).await);
    r.step("empty", goto("", vec![]).await);
    r.step("proxy", goto("http://nowhere.test/", vec![]).await);
    r.step("file", goto("file:///no/such/file", vec![]).await);
    r.step("blank", goto("about:blank", vec![]).await);
    r.step("set content", page.set_content(&html("<p>set</p>", "Set"), Default::default()).await);
    r.step("content", page.content().await);
    r.step("raw error", cdp.send("Page.navigate", json!({})).await);
    r.step("raw unknown", cdp.send("No.such", Value::Null).await);
    r.step("raw", cdp.send("Runtime.evaluate", json!({ "expression": "1+1" })).await);
    cdp.detach().await.unwrap();
    r.step("detached", cdp.send("Runtime.enable", Value::Null).await);
    r.step("detach twice", cdp.detach().await);
    r.note("steps", json!({ "detached": cdp.detached() }));
    page.bring_to_front().await.unwrap();
    page.close().await.unwrap();
    r.step("closed goto", goto("about:blank", vec![]).await);
    r.step("closed evaluate", page.evaluate("1").await);
    r.step("closed session", page.create_cdp_session().await.map(|_| ()));
    r.step("closed close", page.close().await);
    browser.disconnect().await.unwrap();
    r.note("steps", json!({ "connected": browser.connected() }));
    r.step("disconnected", browser.new_page().await.map(|_| ()));
    // Chromium's end was not waited for.
    r.at.set(r.transcript.len());
    r.check();
}

const HOME: &str = "http://page.test/";
const VALUES: [&str; 29] = [
    r#"1"#,
    r#"1.5"#,
    r#"-0"#,
    r#"NaN"#,
    r#"Infinity"#,
    r#"-Infinity"#,
    r#"10n ** 20n"#,
    r#"undefined"#,
    r#"null"#,
    r#"'ñ😀'"#,
    r#"'\ud83d'"#,
    r#"true"#,
    r#"({ a: [1, { b: null }], c: undefined })"#,
    r#"[]"#,
    r#"new Date(0)"#,
    r#"/x/g"#,
    r#"Promise.resolve(5)"#,
    r#"new Promise((r) => setTimeout(() => r('late'), 5))"#,
    r#"document"#,
    r#"window.script"#,
    r#"(() => 3)()"#,
    r#"() => 3"#,
    r#"Symbol('s')"#,
    r#"2 ** 60"#,
    r#"1e21"#,
    r#"document.title"#,
    r#"new Map([[1, 2]])"#,
    r#"(() => { const o = {}; o.o = o; return o; })()"#,
    r#"document.body.getBoundingClientRect().width"#,
];
const ERRORS: [&str; 15] = [
    r#"throw new TypeError('no ñ')"#,
    r#"throw 'text'"#,
    r#"throw null"#,
    r#"throw undefined"#,
    r#"throw 5"#,
    r#"throw { a: 1 }"#,
    r#"nothing.here"#,
    r#"syntax error"#,
    r#"Promise.reject(new RangeError('later'))"#,
    r#"Promise.reject('plain')"#,
    r#"(() => { class Mine extends Error { name = 'Mine' }; throw new Mine('own'); })()"#,
    r#"(() => { const e = new Error('multi\nline'); throw e; })()"#,
    r#"throw new Error('')"#,
    r#"(() => { const e = new Error('x'); e.name = ''; throw e; })()"#,
    r#""#,
];
const LOGS: [&str; 17] = [
    r#"console.log('checked', 3, null, undefined, true, 1.5, -0, 10n)"#,
    r#"console.info('info')"#,
    r#"console.warn('careful')"#,
    r#"console.error('bad', { a: 1 }, [1, 2])"#,
    r#"console.debug('d')"#,
    r#"console.dir({ a: 1 })"#,
    r#"console.table([1])"#,
    r#"console.trace('t')"#,
    r#"console.assert(false, 'as')"#,
    r#"console.log()"#,
    r#"console.log(document.body, window, () => 1, Symbol('q'), new Error('in log'))"#,
    r#"console.count()"#,
    r#"console.group('g')"#,
    r#"console.log('%s and %d', 'a', 4)"#,
    r#"console.log('x'.repeat(20))"#,
    r#"console.clear()"#,
    r#"console.timeEnd('none')"#,
];
const THROWING: [&str; 10] = [
    r#"function explode() { throw new Error('boom'); } explode()"#,
    r#"throw 'only text'"#,
    r#"throw null"#,
    r#"throw 7"#,
    r#"throw { own: 1 }"#,
    r#"Promise.reject(new TypeError('unhandled'))"#,
    r#"null.x"#,
    r#"class E extends Error { constructor(m) { super(m); this.name = 'Named'; } } throw new E('mine')"#,
    r#"const e = new Error('no stack'); e.stack = undefined; throw e"#,
    r#"throw new Error('two\nlines')"#,
];

fn pages(url: &str) -> Option<ResponseForRequest> {
    let page = |status, content_type: &str, headers: &[(&str, &str)], body: &str| {
        Some(ResponseForRequest {
            status,
            content_type: Some(content_type.to_owned()).filter(|t| !t.is_empty()),
            headers: headers.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect(),
            body: body.into(),
        })
    };
    match url.split('#').next().unwrap() {
        "http://page.test/" => {
            let body = r#"<h1>Ñandú</h1><img src="/a.png"><iframe src="/frame" name="inner"></iframe><iframe src="http://other.test/far"></iframe><script src="/s.js"></script>"#;
            page(200, "text/html; charset=utf-8", &[], &html(body, "Página"))
        }
        "http://page.test/frame" => page(200, "text/html", &[], "<p>frame</p><script>console.log('from the frame', location.href)</script>"),
        "http://other.test/far" => page(200, "text/html", &[], "<p>far</p><script>console.log('from afar', location.href)</script>"),
        "http://page.test/s.js" => page(200, "text/javascript", &[("X-Some", "a"), ("X-Some", "b"), ("Access-Control-Allow-Origin", "*")], "window.script = 1"),
        "http://page.test/json" => page(418, "application/json", &[], r#"{"é":1}"#),
        "http://page.test/empty" => page(204, "", &[], ""),
        "http://page.test/missing" => page(404, "text/html", &[], "<p>no</p>"),
        _ => None,
    }
}
fn size(data: Result<String>) -> Result<String> {
    let bytes = rt::base64::decode(data?);
    let at = |i: usize| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap());
    Ok(format!("{}x{}", at(16), at(20)))
}
fn clip(x: f64, y: f64, width: f64, height: f64, scale: Option<f64>) -> Option<ScreenshotClip> {
    Some(ScreenshotClip { x, y, width, height, scale })
}

#[rt::test]
async fn preview() {
    let r = Recording::load("preview");
    let download_behavior = Some(DownloadBehavior { policy: DownloadPolicy::Deny, download_path: None });
    let browser = connect(ConnectOptions { transport: Some(r.transport()), default_viewport: None, download_behavior, ..Default::default() }).await.unwrap();
    let page = browser.new_page().await.unwrap();
    listen(&page, &r);
    page.evaluate_on_new_document("delete window.RTCPeerConnection;").await.unwrap();
    page.set_viewport(Some(Viewport { width: 320, height: 200, ..Default::default() })).await.unwrap();
    let v = page.viewport().unwrap();
    r.note("steps", json!({ "viewport": { "width": v.width, "height": v.height } }));
    page.set_request_interception(true).await.unwrap();
    let e = page.events();
    let own = r.clone();
    e.request.on(move |request| {
        let url = request.url();
        own.note("requests", json!([request.method(), url, request.resource_type(), request.is_navigation_request(), request.frame().map(|f| f.url())]));
        let handled = match pages(url) {
            Some(known) => request.respond(known),
            None if url.ends_with("/refused") => request.abort("accessdenied"),
            None if url.ends_with(".png") => request.abort("aborted"),
            None => request.continue_(Default::default()),
        };
        let own = own.clone();
        rt::spawn(async move {
            if let Err(e) = handled.await {
                own.note("unhandled", failure(&e));
            }
        })
        .detach();
    });
    let own = r.clone();
    e.response.on(move |x| own.note("responses", json!([x.url(), x.status(), x.status_text(), x.headers(), x.from_cache(), x.frame().map(|f| f.url())])));
    let own = r.clone();
    e.requestfinished.on(move |x| own.note("finished", x.url().into()));
    let own = r.clone();
    e.requestfailed.on(move |x| own.note("failed", json!([x.url(), x.failure()])));
    let own = r.clone();
    e.console.on(move |m| {
        let at = m.location();
        let mut location = json!({ "url": at.url, "lineNumber": at.line_number, "columnNumber": at.column_number });
        location.as_object_mut().unwrap().retain(|_, v| !v.is_null());
        own.note("console", json!([m.message_type(), m.text(), m.args().len(), location, m.stack_trace().len()]));
    });
    let own = r.clone();
    e.pageerror.on(move |e| {
        own.note("pageerrors", match e {
            PageError::Error { name, message, stack } => json!([name, message, e.to_string(), stack]),
            PageError::Value(v) => json!(["thrown", v.shown(), e.to_string()]),
        });
    });
    let goto = |path: &str| page.goto(&format!("{HOME}{path}"), Default::default());
    r.step("goto", page.goto(&format!("{HOME}#frag=1"), GoToOptions { timeout: Some(0), ..Default::default() }).await);
    let frames: Vec<Value> = page.frames().iter().map(|f| json!([f.url(), f.name(), f.parent_frame().is_some()])).collect();
    r.note("steps", json!({ "url": page.url(), "frames": frames }));
    r.step("body", async {
        let x = goto("json").await?.unwrap();
        let (text, bytes) = (x.text().await?, x.buffer().await?);
        let request = x.request();
        Ok(json!([x.status(), x.status_text(), text, bytes.len(), request.redirect_chain().len(), request.response().is_some_and(|y| y.url() == x.url())]))
    }.await);
    r.step("no content", goto("empty").await);
    r.step("missing", goto("missing").await);
    r.step("refused", goto("refused").await);
    r.step("goto home", goto("").await);
    for value in VALUES {
        r.step(&format!("value {value}"), page.evaluate(value).await);
    }
    for error in ERRORS {
        r.step(&format!("error {error}"), page.evaluate(error).await);
    }
    for log in LOGS {
        r.step(&format!("log {log}"), page.evaluate(&format!("{log}; 0")).await);
    }
    for source in THROWING {
        let thrown = rt::Deferred::new();
        let t = thrown.clone();
        page.events().pageerror.once(move |_| _ = t.resolve(()));
        page.evaluate(&format!("setTimeout(() => {{ {source} }}); 0")).await.unwrap();
        thrown.promise().await;
    }
    let shot = |options: ScreenshotOptions| page.screenshot_base64(options);
    let none = ScreenshotOptions::default;
    r.step("screenshot", size(shot(none()).await));
    let png = Some(ImageFormat::Png);
    r.step("clip", size(shot(ScreenshotOptions { image_type: png, clip: clip(0.0, 0.0, 50.0, 700.0, None), capture_beyond_viewport: Some(true), ..none() }).await));
    r.step("clip fractions", size(shot(ScreenshotOptions { clip: clip(0.4, 1.6, 10.5, 20.2, Some(0.5)), ..none() }).await));
    r.step("clip in viewport", size(shot(ScreenshotOptions { clip: clip(300.0, 0.0, 50.0, 700.0, None), capture_beyond_viewport: Some(false), ..none() }).await));
    let jpeg = Some(ImageFormat::Jpeg);
    let options = ScreenshotOptions { image_type: jpeg, quality: Some(40.0), clip: clip(0.0, 0.0, 20.0, 20.0, None), capture_beyond_viewport: Some(true), ..none() };
    r.step("jpeg", shot(options).await.map(|d| d[..4].to_owned()));
    r.step("full page", size(shot(ScreenshotOptions { full_page: true, ..none() }).await));
    r.step("full page in viewport", size(shot(ScreenshotOptions { full_page: true, capture_beyond_viewport: Some(false), omit_background: true, ..none() }).await));
    r.step("quality too high", shot(ScreenshotOptions { image_type: jpeg, quality: Some(101.0), ..none() }).await);
    r.step("quality of png", shot(ScreenshotOptions { quality: Some(10.0), ..none() }).await);
    r.step("quality of png named", shot(ScreenshotOptions { image_type: png, quality: Some(0.0), ..none() }).await);
    r.step("no width", shot(ScreenshotOptions { clip: clip(0.0, 0.0, 0.0, 1.0, None), ..none() }).await);
    r.step("no height", shot(ScreenshotOptions { clip: clip(0.0, 0.0, 1.0, -1.0, None), ..none() }).await);
    r.step("clip and full page", shot(ScreenshotOptions { full_page: true, clip: clip(0.0, 0.0, 1.0, 1.0, None), ..none() }).await);
    let mobile = Viewport { width: 200, height: 300, device_scale_factor: Some(2.0), is_mobile: true, has_touch: true, is_landscape: true };
    r.step("mobile", page.set_viewport(Some(mobile)).await);
    r.step("ratio", page.evaluate("devicePixelRatio + ' ' + innerHeight").await);
    r.step("no viewport", page.set_viewport(None).await);
    let itself = page.wait_for_navigation(wait(Load));
    page.evaluate("location.href = '/json'; 0").await.unwrap();
    r.step("navigated itself", itself.await);
    let itself = page.wait_for_navigation(Default::default());
    page.evaluate("location.href = '#there'; 0").await.unwrap();
    r.step("moved itself", itself.await);
    r.step("interception off", page.set_request_interception(false).await);
    r.step("not intercepted", goto("missing").await);
    closed(browser.close(), &r).await;
    r.note("steps", json!({ "connected": browser.connected() }));
    r.check();
}
/// Chromium may hang up a little after it said that it closes.
async fn closed(closing: Async<()>, r: &Recording) {
    closing.await.unwrap();
    if r.transcript[r.at.get()..].iter().all(|e| e.get("o").is_none()) {
        r.at.set(r.transcript.len());
    }
}

#[rt::test]
async fn extras() {
    let r = Recording::load("extras");
    let browser = connect(ConnectOptions { transport: Some(r.transport()), ..Default::default() }).await.unwrap();
    let page = browser.new_page().await.unwrap();
    let v = page.viewport().unwrap();
    r.note("steps", json!({ "viewport": { "width": v.width, "height": v.height } }));
    listen(&page, &r);
    let e = page.events();
    let own = r.clone();
    e.console.on(move |m| own.note("console", json!([m.message_type(), m.text(), m.args().len()])));
    let own = r.clone();
    e.pageerror.on(move |e| {
        let PageError::Error { name, message, .. } = e else { panic!("{e}") };
        own.note("pageerrors", json!([name, message]));
    });
    for (what, emitter) in [("created", &e.workercreated), ("destroyed", &e.workerdestroyed)] {
        let own = r.clone();
        emitter.on(move |w| own.note("workers", json!([what, w.url().split(':').next()])));
    }
    page.goto("about:blank", Default::default()).await.unwrap();
    let said = next(&e.console, |m| m.text() == "worker 1");
    let threw = next(&e.pageerror, |_| true);
    page.evaluate("window.w = new Worker(URL.createObjectURL(new Blob([\"console.log('worker', 1); setTimeout(() => { throw new Error('in worker') })\"]))); 0").await.unwrap();
    said.await;
    r.note("steps", json!({ "workers": page.workers().len() }));
    threw.await;
    let gone = next(&e.workerdestroyed, |_| true);
    page.evaluate("w.terminate()").await.unwrap();
    gone.await;
    r.note("steps", json!({ "workers": page.workers().len() }));

    let own = r.clone();
    e.dialog.on(move |d| {
        own.note("dialogs", json!([d.dialog_type(), d.message(), d.default_value()]));
        let (own, d) = (own.clone(), d.clone());
        rt::spawn(async move {
            match (d.dialog_type(), d.message()) {
                ("prompt", _) => d.accept(Some("typed")).await.unwrap(),
                (_, "no") => d.dismiss().await.unwrap(),
                _ => d.accept(None).await.unwrap(),
            }
            own.step("dialog again", d.accept(None).await);
            own.step("dialog dismissed again", d.dismiss().await);
        })
        .detach();
    });
    for (what, source) in [("alert", "alert('hey')"), ("confirm", "confirm('yes')"), ("confirm no", "confirm('no')"), ("prompt", "prompt('name?', 'x')")] {
        r.step(what, page.evaluate(source).await);
    }

    let popup = next(&e.popup, |_| true);
    page.evaluate("window.open('about:blank#popup'); 0").await.unwrap();
    let opened = popup.await.unwrap();
    let targets: Vec<_> = browser.targets().iter().map(|t| t.target_type().as_str()).collect();
    let opener = opened.target().unwrap().opener().unwrap();
    r.note("steps", json!({ "popup": opened.url(), "pages": browser.pages().await.unwrap().len(), "targets": targets, "opener": Rc::ptr_eq(&opener, &page.target().unwrap()) }));
    opened.close().await.unwrap();

    let attached = next(&e.frameattached, |_| true);
    page.evaluate("document.body.innerHTML = '<iframe srcdoc=\"<p>in</p>\"></iframe>'; 0").await.unwrap();
    let frame = attached.await;
    let detached = next(&e.framedetached, |_| true);
    page.evaluate("document.querySelector('iframe').remove(); 0").await.unwrap();
    detached.await;
    let hidden = |e: Error| Error::new(e.message().replace(&frame.id(), "…"));
    r.step("detached frame", frame.evaluate("1").await.map_err(hidden));

    let crashed = next(&e.error, |_| true);
    let pending = page.evaluate("new Promise(() => {})");
    r.step("crash", page.goto("chrome://crash", Default::default()).await);
    r.note("steps", json!({ "crashed": failure(&crashed.await) }));
    let (own, pending) = (r.clone(), pending);
    let cut_off = rt::spawn(async move { own.step("cut off", pending.await) });
    closed(browser.close(), &r).await;
    cut_off.await;
    r.note("steps", json!({ "connected": browser.connected() }));
    r.check();
}
/// The first event that is `wanted`, from now on.
fn next<E: Clone + 'static>(emitter: &rt::events::Emitter<E>, wanted: impl Fn(&E) -> bool + 'static) -> rt::Promise<E> {
    let found = rt::Deferred::new();
    let f = found.clone();
    emitter.on(move |e| {
        if !f.is_settled() && wanted(e) {
            f.resolve(e.clone());
        }
    });
    found.promise()
}

#[rt::test(paused)]
async fn waits() {
    let r = Recording::load("waits");
    let options = ConnectOptions { default_viewport: None, protocol_timeout: Some(1500), slow_mo: 1, ..Default::default() };
    let filter: TargetFilterCallback = Rc::new(|t| t.target_type() != TargetType::Other);
    let browser = connect(ConnectOptions { transport: Some(r.transport()), target_filter: Some(filter), ..options }).await.unwrap();
    let page = browser.new_page().await.unwrap();
    page.set_request_interception(true).await.unwrap();
    let own = r.clone();
    page.events().request.on_async(move |request| {
        let r = own.clone();
        Box::pin(async move {
            let name = request.url().rsplit('/').next().unwrap().to_owned();
            if name == "never" {
                return;
            }
            let chain: Vec<_> = request.redirect_chain().iter().map(|r| r.url().to_owned()).collect();
            let what = json!([
                request.method(), request.url(), request.resource_type(), request.is_navigation_request(), request.frame().map(|f| f.url()),
                request.post_data(), request.has_post_data(), chain
            ]);
            r.note("requests", what);
            let tries = async |what: &str, promise: Async<()>| r.note("handled", json!({ (format!("{name} {what}")): promise.await.map_or_else(|e| failure(&e), |v| v.shown()) }));
            let answer = |status, headers: &[(&str, &str)], content_type: Option<&str>, body: &str| {
                let headers = headers.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect();
                request.respond(ResponseForRequest { status, headers, content_type: content_type.map(str::to_owned), body: body.into() })
            };
            match name.as_str() {
                "twice" => {
                    tries("bad code", request.abort("no such code")).await;
                    tries("first", answer(0, &[], Some("text/html"), "<p>twice</p>")).await;
                    tries("second", request.abort("failed")).await;
                    tries("third", request.continue_(Default::default())).await;
                    r.note("handled", json!({ "is": request.is_intercept_resolution_handled() }));
                }
                "header" => {
                    tries("header", answer(200, &[("a b", "c")], None, "x")).await;
                    tries("again", answer(200, &[], Some("text/html"), "fine")).await;
                }
                "changed" => {
                    let text = |s: &str| Some(s.to_owned());
                    let headers = Some(vec![("X-A".to_owned(), "b".to_owned())]);
                    let overrides = ContinueRequestOverrides { url: text("http://page.test/elsewhere"), method: text("POST"), post_data: text("ñ=1"), headers };
                    tries("changed", request.continue_(overrides)).await;
                }
                "redirected" => tries("redirected", answer(302, &[("Location", "/twice")], None, "")).await,
                _ => tries("other", answer(200, &[], Some("text/html"), "<p>other</p>")).await,
            }
        })
    });
    let own = r.clone();
    page.events().requestfailed.on(move |x| own.note("failed", json!([x.url(), x.failure()])));
    let goto = |path: &str, timeout: Option<i64>| page.goto(&format!("{HOME}{path}"), GoToOptions { timeout, ..Default::default() });
    r.step("timeout", goto("never", Some(200)).await);
    page.set_default_timeout(180);
    r.step("default timeout", goto("never", None).await);
    page.set_default_navigation_timeout(150);
    r.step("default navigation timeout", goto("never", None).await);
    r.step("reload timeout", page.reload(WaitForOptions { timeout: Some(120), ..Default::default() }).await);
    r.step("wait timeout", page.wait_for_navigation(Default::default()).await);
    let abort = rt::abort::AbortController::new();
    let waited = page.wait_for_navigation(WaitForOptions { signal: Some(abort.signal()), timeout: Some(0), ..Default::default() });
    abort.abort_with(Error::new("enough"));
    r.step("aborted", waited.await);
    r.step("wait for no target", browser.wait_for_target(|t| t.url() == "no", 100).await.map(|_| ()));
    r.step("wait for target", browser.wait_for_target(|t| t.target_type() == TargetType::Page, 30_000).await.map(|t| t.target_type().as_str().to_owned()));
    let cdp = page.create_cdp_session().await.unwrap();
    let never = json!({ "expression": "new Promise(() => {})", "awaitPromise": true });
    r.step("command timeout", cdp.send_with("Runtime.evaluate", never, CommandOptions { timeout: Some(100) }).await);
    r.step("twice", goto("twice", None).await);
    page.set_default_navigation_timeout(30_000);
    r.step("header", goto("header", None).await);
    r.step("changed", goto("changed", None).await);
    let redirected = goto("redirected", None).await.map(|x| {
        let x = x.unwrap();
        let chain = x.request().redirect_chain();
        let chain: Vec<Value> = chain.iter().map(|q| json!([q.url(), q.response().unwrap().status(), q.response().unwrap().headers()["location"]])).collect();
        json!([x.url(), x.status(), chain])
    });
    r.step("redirected", redirected);
    r.step("post", page.evaluate("fetch('/posted', { method: 'POST', body: 'ñ 1' }).then((r) => r.text())").await);
    r.step("post bytes", page.evaluate("fetch('/bytes', { method: 'POST', body: new Uint8Array([255, 0, 65]) }).then((r) => r.text())").await);
    r.step("protocol timeout", page.evaluate("new Promise(() => {})").await);
    let (own, first) = (r.clone(), goto("never", Some(5000)));
    let first = rt::spawn(async move { own.step("interrupted", first.await) });
    r.step("interrupting", goto("twice", None).await);
    first.await;
    let (own, cut) = (r.clone(), goto("never", Some(5000)));
    let cut_off = rt::spawn(async move { own.step("closed under it", cut.await) });
    page.close().await.unwrap();
    cut_off.await;
    browser.disconnect().await.unwrap();
    r.at.set(r.transcript.len());
    r.check();
}

#[rt::test]
async fn server() {
    let r = Recording::load("server");
    let base = r.expected_log["given"][0].as_str().unwrap().to_owned();
    r.note("given", base.as_str().into());
    let browser = connect(ConnectOptions { transport: Some(r.transport()), default_viewport: None, ..Default::default() }).await.unwrap();
    let page = browser.new_page().await.unwrap();
    let e = page.events();
    let own = r.clone();
    e.request.on(move |x| {
        let what = json!([x.method(), x.url(), x.resource_type(), x.is_navigation_request(), x.frame().map(|f| f.url()), x.redirect_chain().len()]);
        own.note(&format!("request {}", x.url()), what);
    });
    let own = r.clone();
    e.response.on(move |x| {
        let headers = x.headers();
        let what = json!([x.status(), x.status_text(), x.from_cache(), x.from_service_worker(), headers.get("location"), headers.get("set-cookie")]);
        own.note(&format!("response {}", x.url()), what);
    });
    let own = r.clone();
    e.requestservedfromcache.on(move |x| own.note("from cache", x.url().into()));
    let own = r.clone();
    e.requestfinished.on(move |x| own.note(&format!("finished {}", x.url()), x.response().map(|r| r.status()).into()));
    let own = r.clone();
    e.requestfailed.on(move |x| own.note(&format!("failed {}", x.url()), x.failure().into()));
    let goto = |path: &str, wait_until: Vec<PuppeteerLifeCycleEvent>| page.goto(&format!("{base}{path}"), GoToOptions { wait_until, ..Default::default() });
    r.step("home", goto("/", vec![]).await);
    r.step("redirected", async {
        let x = goto("/from", vec![]).await?.unwrap();
        let chain: Vec<Value> = x.request().redirect_chain().iter().map(|q| json!([q.url(), q.response().unwrap().status()])).collect();
        Ok(json!([x.url(), chain, x.text().await?.encode_utf16().count()]))
    }.await);
    let x = goto("/from", vec![]).await.unwrap().unwrap();
    r.step("redirect body", x.request().redirect_chain()[0].response().unwrap().buffer().await.map(|_| ()));
    r.step("reload", page.reload(WaitForOptions { wait_until: vec![Load, PuppeteerLifeCycleEvent::NetworkIdle2], ..Default::default() }).await);
    r.step("slow", goto("/slow", vec![PuppeteerLifeCycleEvent::NetworkIdle0]).await.unwrap().unwrap().text().await);
    r.step("cut", goto("/cut", vec![]).await);
    let x = goto("/missing", vec![]).await.unwrap().unwrap();
    r.step("missing", x.text().await.map(|t| json!([x.status(), x.ok(), t])));
    page.close().await.unwrap();
    browser.disconnect().await.unwrap();
    r.at.set(r.transcript.len());
    r.check();
}

#[rt::test]
async fn ahead() {
    let r = Recording::load("ahead");
    let base = r.expected_log["given"][0].as_str().unwrap().to_owned();
    r.note("given", base.as_str().into());
    let default_viewport = Some(Viewport { width: 300, height: 200, ..Default::default() });
    let browser = connect(ConnectOptions { transport: Some(r.transport()), default_viewport, ..Default::default() }).await.unwrap();
    let page = browser.new_page().await.unwrap();
    listen(&page, &r);
    let own = r.clone();
    page.events().console.on(move |m| own.note("console", m.text().into()));
    let ahead = next(&page.events().requestfinished, |q| q.url().ends_with("/next"));
    let goto = |path: &str| page.goto(&format!("{base}{path}"), Default::default());
    r.step("first", goto("/").await);
    ahead.await;
    r.step("still", page.evaluate("document.title").await);
    let target = page.target().unwrap();
    let navigated = page.wait_for_navigation(Default::default());
    _ = page.evaluate("location.href = '/next'; 0").await;
    r.step("navigated", navigated.await.map(drop));
    r.step("title", page.title().await);
    r.step("ahead", page.evaluate("[location.pathname, performance.getEntriesByType('navigation')[0].activationStart > 0, innerWidth]").await);
    let another = !same(&page.target().unwrap(), &target);
    r.note("steps", json!({ "url": page.url(), "another": another, "frames": page.frames().len(), "workers": page.workers().len() }));
    r.step("on", goto("/a").await);
    r.step("and on", goto("/b").await);
    page.evaluate("window.kept = 1; 0").await.unwrap();
    r.step("back", page.go_back(Default::default()).await.map(drop));
    r.step("title back", page.title().await);
    r.step("forward", page.go_forward(Default::default()).await.map(drop));
    r.step("kept", page.evaluate("[document.title, window.kept]").await);
    r.step("screenshot", size(page.screenshot_base64(Default::default()).await));
    let cdp = page.create_cdp_session().await.unwrap();
    r.step("session", cdp.send("Runtime.evaluate", json!({ "expression": "document.title" })).await.map(|a| a["result"]["value"].clone()));
    page.close().await.unwrap();
    r.note("steps", json!({ "closed": page.is_closed() }));
    browser.disconnect().await.unwrap();
    r.at.set(r.transcript.len());
    r.check();
}
