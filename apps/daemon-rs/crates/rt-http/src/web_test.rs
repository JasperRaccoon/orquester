//! The programs of `tests/oracle/web.mjs`: `undici.request` and `fetch` against a scripted server give what Node gives,
//! and send what Node sends.
use crate::common::{HeaderValue, HeadersInit, HttpHeaders};
use crate::fetch::{self, BodyInit, ReadableStream, Redirect, RequestInit};
use crate::undici::{
    self, Agent, AgentOptions, Connect, ConnectTarget, ConnectorOptions, DispatchBody, Dispatcher, MockAgent, MockIntercept, MockReply, RequestOptions,
    build_connector,
};
use futures::StreamExt;
use futures::stream::LocalBoxStream;
use rt_core::abort::{AbortController, AbortSignal};
use rt_core::runtime::run_test;
use rt_core::time::{set_timeout, sleep};
use rt_core::{Error, Promise, Result, spawn};
use rt_js::url::UrlSearchParams;
use rt_js::{base64, crypto};
use rt_process::dns::LookupAddress;
use rt_process::net;
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

fn latin1(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u8).collect()
}
fn from_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}
fn clean(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(':') {
        out.push_str(&rest[..=at]);
        rest = &rest[at + 1..];
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if (4..=5).contains(&digits) {
            out.push_str("PORT");
            rest = &rest[digits..];
        }
    }
    out + rest
}
fn shape(e: &Error) -> Value {
    let mut out = json!({"name": e.name(), "message": clean(e.message()), "code": e.code()});
    // A DOMException's number.
    if out["name"] == "AbortError" && out["code"] == "ABORT_ERR" {
        out["code"] = json!(20);
    }
    if out["message"] == "Request was cancelled." {
        // A DOMException given no name.
        out["code"] = json!(0);
    }
    if out["name"] == "TimeoutError" && out["code"].is_null() {
        out["code"] = json!(23);
    }
    if let Some(cause) = e.cause() {
        out["cause"] = shape(cause);
    }
    out
}

type Wire = Rc<RefCell<Vec<Rc<RefCell<Vec<String>>>>>>;
/// The length of the first whole request in `text`, or 0.
fn whole(text: &str) -> usize {
    let Some(head) = text.find("\r\n\r\n").map(|i| i + 4) else { return 0 };
    let h = text[..head].to_lowercase();
    if h.contains("\r\ntransfer-encoding: chunked") {
        return text[head..].find("0\r\n\r\n").map_or(0, |i| head + i + 5);
    }
    let n = h.split("\r\ncontent-length: ").nth(1).and_then(|r| r.split("\r\n").next()).map_or(0, |n| n.parse().unwrap());
    // `text` is Latin-1: a character is a byte.
    match text[head..].char_indices().map(|(i, _)| i).chain([text.len() - head]).nth(n) {
        Some(end) => head + end,
        None => 0,
    }
}
async fn play(s: net::Socket, reply: Vec<Value>) {
    for step in reply {
        match &step {
            Value::String(t) => {
                s.write(latin1(&t.replace(":PORT", &format!(":{}", s.local_port().unwrap()))));
            }
            step => match step[0].as_str().unwrap() {
                "repeat" => {
                    s.write(repeated(step));
                }
                "base64" => {
                    s.write(base64::decode(step[1].as_str().unwrap()));
                }
                "wait" => sleep(step[1].as_i64().unwrap()).await,
                "end" => s.end(),
                "destroy" => s.destroy(),
                "reset" => s.reset_and_destroy(),
                other => panic!("{other}"),
            },
        }
    }
}
async fn serve(connections: Vec<Value>, wire: Wire) -> (net::Server, Rc<RefCell<Vec<net::Socket>>>) {
    let open: Rc<RefCell<Vec<net::Socket>>> = Rc::default();
    let all = open.clone();
    let server = net::create_server(net::ServerOptions { no_delay: true, ..Default::default() }, move |s| {
        let at = wire.borrow().len().min(connections.len() - 1);
        let replies: Vec<Value> = connections[at].as_array().unwrap().clone();
        let first = replies.first().is_some_and(|r| r[0] == "first");
        let got: Rc<RefCell<Vec<String>>> = Rc::default();
        wire.borrow_mut().push(got.clone());
        all.borrow_mut().push(s.clone());
        s.on_error(|_| {});
        let turn: Rc<RefCell<Promise<()>>> = Rc::new(RefCell::new(Promise::resolved(())));
        let socket = s.clone();
        let next = move |reply: Vec<Value>| {
            let before = turn.borrow().clone();
            let s = socket.clone();
            *turn.borrow_mut() = spawn(async move {
                before.await;
                play(s, reply).await;
            });
        };
        if first {
            next(replies[0].as_array().unwrap()[1..].to_vec());
        }
        let text = RefCell::new(String::new());
        s.on_data(move |c| {
            text.borrow_mut().push_str(&from_latin1(c));
            loop {
                let n = whole(&text.borrow());
                if n == 0 {
                    break;
                }
                let one: String = text.borrow_mut().drain(..n).collect();
                got.borrow_mut().push(clean(&one));
                let at = got.borrow().len() - usize::from(!first);
                next(replies.get(at).and_then(|r| r.as_array().cloned()).unwrap_or_default());
            }
        });
    });
    server.listen((0, "127.0.0.1")).await.unwrap();
    (server, open)
}

fn pieces(list: &[Value]) -> LocalBoxStream<'static, Result<bytes::Bytes>> {
    let list = list.to_vec();
    futures::stream::iter(list)
        .filter_map(|p| async move {
            match &p {
                Value::String(t) => Some(Ok(t.clone().into())),
                p if p[0] == "repeat" => Some(Ok(repeated(p).into())),
                p if p[0] == "wait" => {
                    sleep(p[1].as_i64().unwrap()).await;
                    None
                }
                p => Some(Err(Error::new(p[1].as_str().unwrap()))),
            }
        })
        .boxed_local()
}
fn repeated(p: &Value) -> String {
    p[1].as_str().unwrap().repeat(p[2].as_u64().unwrap() as usize)
}
fn header(v: &Value) -> HeaderValue {
    match v {
        Value::Array(l) => l.iter().map(|v| v.as_str().unwrap().to_string()).collect::<Vec<_>>().into(),
        v => v.as_str().unwrap().into(),
    }
}
fn signal_of(o: &Value) -> Option<AbortSignal> {
    let c = AbortController::new();
    match &o["signal"] {
        Value::Null => return None,
        Value::String(s) if s == "now" => c.abort(),
        Value::String(_) => c.abort_with(Error::new("because")),
        Value::Number(ms) => {
            let c = c.clone();
            set_timeout(ms.as_i64().unwrap(), move || c.abort());
        }
        s => return Some(AbortSignal::timeout(s["timeout"].as_i64().unwrap())),
    }
    Some(c.signal())
}
fn text(o: &Value, key: &str) -> Option<String> {
    o[key].as_str().map(str::to_string)
}
fn url_of(o: &Value, base: &str) -> String {
    let path = o["path"].as_str().unwrap();
    if path.starts_with('/') { format!("{base}{path}") } else { path.to_string() }
}

async fn request(o: Value, base: String, agent: Dispatcher) -> Result<Value> {
    let body: Option<DispatchBody> = match &o["body"] {
        Value::Null => None,
        Value::String(s) => Some(s.as_str().into()),
        Value::Array(l) => Some(DispatchBody::Stream(pieces(l))),
        b => Some(latin1(b["bytes"].as_str().unwrap()).into()),
    };
    let headers: HttpHeaders = o["headers"].as_object().map(|h| h.iter().map(|(k, v)| (k.clone(), header(v))).collect()).unwrap_or_default();
    let options = RequestOptions {
        dispatcher: Some(agent),
        method: text(&o, "method"),
        headers: HeadersInit::Object(headers),
        body,
        signal: signal_of(&o),
        headers_timeout: o["headersTimeout"].as_i64(),
        body_timeout: o["bodyTimeout"].as_i64(),
        reset: o["reset"].as_bool(),
        high_water_mark: None,
    };
    let r = undici::request(url_of(&o, &base), options).await?;
    let mut out = Map::new();
    out.insert("status".into(), json!(r.status_code));
    out.insert("headers".into(), r.headers.iter().map(|(k, v)| json!([k, v])).collect());
    r.body.on_error(|_| {});
    if let Some(ms) = o["after"].as_i64() {
        sleep(ms).await;
    }
    let mut destroyed = None;
    let read = async {
        Ok::<_, Error>(Some(match o["read"].as_str().unwrap_or("text") {
            "dump" => {
                r.body.dump(None).await?;
                return Ok(None);
            }
            "destroy" => {
                r.body.destroy();
                sleep(5).await;
                destroyed = r.body.errored();
                return Ok(None);
            }
            how @ ("iterate" | "first") => {
                let mut all = String::new();
                let mut chunks = Box::pin(r.body.iter());
                while let Some(c) = chunks.next().await {
                    all.push_str(&from_latin1(&c?));
                    if how == "first" {
                        all.truncate(1);
                        break;
                    }
                }
                json!(all)
            }
            "bytes" => json!(r.body.bytes().await?),
            "json" => r.body.json().await?,
            _ => json!(r.body.text().await?),
        }))
    };
    match read.await {
        Ok(Some(body)) => drop(out.insert("body".into(), body)),
        Ok(None) => {}
        Err(e) => drop(out.insert("failed".into(), shape(&e))),
    }
    if let Some(e) = destroyed {
        out.insert("errored".into(), shape(&e));
    }
    if !r.trailers().is_empty() {
        out.insert("trailers".into(), json!(r.trailers()));
    }
    Ok(Value::Object(out))
}

async fn fetch(o: Value, base: String, agent: Dispatcher) -> Result<Value> {
    let headers = match &o["headers"] {
        Value::Array(l) => HeadersInit::List(l.iter().map(|h| (h[0].as_str().unwrap().into(), header(&h[1]))).collect()),
        Value::Object(h) => HeadersInit::Object(h.iter().map(|(k, v)| (k.clone(), header(v))).collect()),
        _ => HeadersInit::default(),
    };
    let init = RequestInit {
        method: text(&o, "method"),
        headers,
        body: match &o["body"] {
            Value::Null => BodyInit::None,
            Value::String(s) => s.into(),
            Value::Array(l) => ReadableStream::from_stream(pieces(l)).into(),
            b if b["params"].is_object() => UrlSearchParams::from_pairs(b["params"].as_object().unwrap().iter().map(|(k, v)| (k.as_str(), v.as_str().unwrap()))).into(),
            b => latin1(b["bytes"].as_str().unwrap()).into(),
        },
        signal: signal_of(&o),
        redirect: o["redirect"].as_str().map(|r| match r {
            "manual" => Redirect::Manual,
            "error" => Redirect::Error,
            _ => Redirect::Follow,
        }),
        dispatcher: Some(agent),
    };
    let r = fetch::fetch(url_of(&o, &base), init).await?;
    let mut out = Map::new();
    let mut put = |key: &str, v: Value| drop(out.insert(key.into(), v));
    put("status", json!(r.status()));
    put("text", json!(r.status_text()));
    put("ok", json!(r.ok()));
    put("type", json!(r.kind()));
    put("redirected", json!(r.redirected()));
    put("url", json!(clean(&r.url())));
    put("headers", json!(r.headers().iter().collect::<Vec<_>>()));
    put("none", json!(r.body().is_none()));
    if let Some(ms) = o["after"].as_i64() {
        sleep(ms).await;
    }
    let read = async {
        Ok::<_, Error>(match o["read"].as_str().unwrap_or("text") {
            "cancel" => {
                if let Some(b) = r.body() {
                    b.cancel(None).await?;
                }
                put("used", json!(r.body_used()));
                None
            }
            "iterate" => {
                let mut all = String::new();
                if let Some(b) = r.body() {
                    let mut chunks = b.iter();
                    while let Some(c) = chunks.next().await {
                        all.push_str(&from_latin1(&c?));
                    }
                }
                Some(json!(all))
            }
            "first" => {
                let reader = r.body().unwrap().get_reader()?;
                let first = reader.read().await?;
                put("body", json!(first.map(|c| from_latin1(&c[..1]))));
                reader.cancel(None).await?;
                reader.release_lock();
                None
            }
            "twice" => {
                put("body", json!(r.text().await?));
                r.text().await?;
                None
            }
            "bytes" => Some(json!(r.bytes().await?)),
            "json" => Some(r.json().await?),
            _ => Some(json!(r.text().await?)),
        })
    };
    match read.await {
        Ok(Some(body)) => put("body", body),
        Ok(None) => {}
        Err(e) => put("failed", shape(&e)),
    }
    Ok(Value::Object(out))
}

fn connect_of(o: &Value, port: u16) -> Connect {
    let pin = o["pin"].clone();
    if pin.is_null() {
        return Connect::default();
    }
    let options = ConnectorOptions {
        lookup: Some(Rc::new(move |host, _| {
            let pin = pin.clone();
            Box::pin(async move {
                match pin.as_str() {
                    Some("never") => std::future::pending().await,
                    Some(_) => Err(Error::new(format!("Refusing to resolve {host}")).with_code("ENOTFOUND")),
                    None => Ok(pin.as_array().unwrap().iter().map(|a| LookupAddress { address: a.as_str().unwrap().into(), family: 4 }).collect()),
                }
            })
        })),
        timeout: o["connectTimeout"].as_i64(),
        ..Default::default()
    };
    if o["through"] != true {
        return options.into();
    }
    let to = build_connector(options);
    Connect::with(move |target, callback| to(ConnectTarget { port: port.to_string(), ..target }, callback))
}
fn mock_all(p: &Value, agent: Agent) -> MockAgent {
    let agent = MockAgent::new(Some(agent));
    if !p["netConnect"].is_null() {
        agent.disable_net_connect();
    }
    if let Some(host) = p["netConnect"].as_str() {
        agent.enable_net_connect(Some(host.into()));
    }
    let object = |v: &Value| v.as_object().map(|h| h.iter().map(|(k, v)| (k.clone(), header(v))).collect::<HttpHeaders>()).unwrap_or_default();
    for m in p["mocks"].as_array().unwrap() {
        let on = &m["on"];
        let mut i = agent.get(m["origin"].as_str().unwrap()).unwrap().intercept(MockIntercept {
            path: on["path"].as_str().unwrap().into(),
            method: on["method"].as_str().unwrap_or("GET").into(),
            body: on["body"].as_str().map(Into::into),
            headers: object(&on["headers"]).iter().map(|(k, v)| (k.to_string(), v.to_string().into())).collect(),
        });
        if m["defaults"].is_object() {
            i = i.default_reply_headers(object(&m["defaults"]));
        }
        if m["length"] == true {
            i = i.reply_content_length();
        }
        let mut scope = match m["error"].as_str() {
            Some(e) => i.reply_with_error(Error::new(e)),
            None => i.reply_full(MockReply {
                status: m["status"].as_i64().unwrap() as u16,
                data: text(m, "body").unwrap().into(),
                headers: object(&m["headers"]),
                trailers: object(&m["trailers"]),
            }),
        };
        if let Some(n) = m["times"].as_u64() {
            scope = scope.times(n as u32).unwrap();
        }
        if m["persist"] == true {
            scope = scope.persist();
        }
        if let Some(ms) = m["delay"].as_i64() {
            scope.delay(ms);
        }
    }
    agent
}
fn agent_of(o: &Value, port: u16) -> Agent {
    let n = |key: &str| o[key].as_i64();
    Agent::new(AgentOptions {
        connect: connect_of(o, port),
        connections: n("connections").map(|n| n as usize),
        pipelining: n("pipelining").map(|n| n as usize),
        keep_alive_timeout: n("keepAliveTimeout"),
        headers_timeout: n("headersTimeout"),
        body_timeout: n("bodyTimeout"),
        max_header_size: n("maxHeaderSize").map(|n| n as usize),
        max_response_size: n("maxResponseSize").map(|n| n as u64),
        max_requests_per_client: n("maxRequestsPerClient").map(|n| n as u64),
        ..Default::default()
    })
}
async fn within(p: &Promise<()>) {
    tokio::select! {
        () = p.clone() => {}
        () = sleep(1500) => {}
    }
}
async fn run(p: &Value) -> Value {
    let wire = Wire::default();
    let (server, open) = serve(p["server"].as_array().unwrap().clone(), wire.clone()).await;
    let base = format!("http://127.0.0.1:{}", server.port());
    let agent = agent_of(&p["agent"], server.port());
    let mocks = p["mocks"].is_array().then(|| mock_all(p, agent.clone()));
    let agent: Dispatcher = mocks.clone().map_or_else(|| agent.into(), Into::into);
    let results: Rc<RefCell<Vec<Value>>> = Rc::default();
    let mut going: Vec<Promise<()>> = vec![];
    for (i, o) in p["ops"].as_array().unwrap().iter().enumerate() {
        results.borrow_mut().push(json!("pending"));
        let put = {
            let results = results.clone();
            move |v: Value| results.borrow_mut()[i] = v
        };
        let along = o["along"] == true;
        let (o, agent) = (o.clone(), agent.clone());
        let task = match o["op"].as_str().unwrap() {
            "wait" => {
                sleep(o["ms"].as_i64().unwrap()).await;
                put(Value::Null);
                continue;
            }
            "pending mocks" => {
                put(mocks.as_ref().unwrap().assert_no_pending_interceptors().map_or_else(|e| shape(&e), |()| json!("none")));
                continue;
            }
            op @ ("close" | "destroy") => {
                let done = if op == "close" { agent.close() } else { agent.destroy(text(&o, "error").map(Error::new)) };
                spawn(async move { put(done.await.map_or_else(|e| shape(&e), |()| json!("ok"))) })
            }
            op => {
                let is_fetch = op == "fetch";
                let url = if o["closed"] == true { "http://127.0.0.1:1".to_string() } else { base.clone() };
                spawn(async move {
                    let done = if is_fetch { fetch(o, url, agent).await } else { request(o, url, agent).await };
                    put(done.unwrap_or_else(|e| json!({"error": shape(&e)})));
                })
            }
        };
        going.push(task.clone());
        if !along {
            within(&task).await;
            sleep(4).await;
        }
    }
    let all = spawn(async move {
        for p in going {
            p.await;
        }
    });
    within(&all).await;
    sleep(10).await;
    server.close();
    open.borrow().iter().for_each(|s| s.destroy());
    agent.destroy(None).detach();
    let wire: Vec<Vec<String>> = wire.borrow().iter().map(|c| c.borrow().clone()).filter(|c| !c.is_empty()).collect();
    let mut out = json!({"results": *results.borrow(), "wire": wire});
    shorten(&mut out);
    out
}
fn shorten(v: &mut Value) {
    match v {
        Value::String(s) if s.encode_utf16().count() > 2000 => *s = format!("{} {}", s.encode_utf16().count(), crypto::create_hash("sha1").unwrap().update(s.as_bytes()).digest_hex()),
        Value::Array(l) => l.iter_mut().for_each(shorten),
        Value::Object(o) => o.values_mut().for_each(shorten),
        _ => {}
    }
}

/// Where the two undicis differ and one had to be picked: a text of the parser, and its code, which Node's own lost.
fn comparable(v: &Value) -> String {
    let text = v.to_string().replace("(Expected HTTP/)", "(Expected HTTP/, RTSP/ or ICE/)");
    let mut parts = text.split("\"code\":\"HPE_");
    let first = parts.next().unwrap().to_string();
    parts.fold(first, |all, part| all + "\"code\":null" + part.split_once('"').unwrap().1)
}
#[test]
fn programs_give_what_node_gives() {
    let path = std::env::var("RT_HTTP_WEB").unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/web.json").into());
    let all: Vec<(String, Value, Value)> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let count = all.len();
    let next = Rc::new(Cell::new(0));
    let all = Rc::new(all);
    let (differed, wrong): (Rc<RefCell<Vec<usize>>>, RefCell<Vec<usize>>) = Default::default();
    run_test(false, async {
        let workers: Vec<Promise<()>> = (0..16)
            .map(|_| {
                let (next, all, differed) = (next.clone(), all.clone(), differed.clone());
                spawn(async move {
                    while next.get() < all.len() {
                        let index = next.replace(next.get() + 1);
                        let (name, program, want) = &all[index];
                        // macOS answers with a reset what was sent to a connection closed already.
                        if cfg!(target_os = "macos") && name == "closed at once" {
                            continue;
                        }
                        if comparable(&run(program).await) != comparable(want) {
                            differed.borrow_mut().push(index);
                        }
                    }
                })
            })
            .collect();
        for w in workers {
            w.await;
        }
        // What takes milliseconds in a program is a race on a machine that is busy: what differed is run again by itself.
        for index in differed.take() {
            let (name, program, want) = &all[index];
            let mut got = Value::Null;
            for _ in 0..3 {
                got = run(program).await;
                if comparable(&got) == comparable(want) {
                    break;
                }
            }
            if comparable(&got) != comparable(want) {
                wrong.borrow_mut().push(index);
                if wrong.borrow().len() <= 6 {
                    println!("--- {name}: {}\n got {}\nwant {}\n", program, comparable(&got), comparable(want));
                }
            }
        }
    });
    assert!(wrong.borrow().is_empty(), "{} of {count}: {:?}", wrong.borrow().len(), wrong.borrow());
}

/// What `t.mock.method(Agent.prototype, "dispatch", …)` does in the daemon's tests: production code makes its own
/// agents, a mock agent answers, and what it lets through goes over the transport it was given.
#[test]
fn every_agent_goes_through_the_override() {
    run_test(false, async {
        let transport = Agent::new(AgentOptions::default());
        let network = MockAgent::new(Some(transport));
        network.disable_net_connect();
        network.get("https://acme.com").unwrap().intercept("/").reply(200, "mocked");
        let asked = Rc::new(RefCell::new(vec![]));
        let (a, n) = (asked.clone(), network.clone());
        let guard = undici::override_agent_dispatch(move |_, options, handler| {
            a.borrow_mut().push(options.origin.clone());
            n.dispatch(options, handler)
        });
        let ask = || {
            let agent = Agent::new(AgentOptions { connections: Some(1), ..Default::default() });
            undici::request("https://acme.com/", RequestOptions { dispatcher: Some(agent.into()), ..Default::default() })
        };
        assert_eq!(ask().await.unwrap().body.text().await.unwrap(), "mocked");
        assert_eq!(ask().await.unwrap_err().code(), Some("UND_MOCK_ERR_MOCK_NOT_MATCHED"));
        network.assert_no_pending_interceptors().unwrap();
        drop(guard);
        let refuse: Connect = Connect::with(|_, callback| callback(Err(Error::new("really asked"))));
        let agent = Agent::new(AgentOptions { connect: refuse, ..Default::default() });
        let e = undici::request("https://acme.com/", RequestOptions { dispatcher: Some(agent.into()), ..Default::default() }).await.unwrap_err();
        assert_eq!((e.message(), asked.borrow().len()), ("really asked", 2));
    });
}

/// A server that speaks no HTTP, asked by Node's own agent: the error has no code, unlike the npm package's.
#[test]
fn parser_errors_of_the_own_agent_have_no_code() {
    run_test(false, async {
        let wire = Wire::default();
        let (server, _open) = serve(vec![json!([["SSH-2.0\r\n"]])], wire).await;
        let url = format!("http://127.0.0.1:{}/", server.port());
        let e = fetch::fetch(&url, ()).await.unwrap_err();
        assert_eq!((e.name(), e.message(), e.cause().unwrap().name(), e.cause().unwrap().code()), ("TypeError", "fetch failed", "HTTPParserError", None));
        let init = RequestInit { dispatcher: Some(Agent::default().into()), ..Default::default() };
        let e = fetch::fetch(&url, init).await.unwrap_err();
        assert_eq!(e.cause().unwrap().code(), Some("HPE_INVALID_CONSTANT"));
        server.close();
    });
}

/// A `Headers` as `headers`: its names go out as they were given and in the order they were, before those `fetch` adds.
/// Recorded with Node 24.22.1.
#[test]
fn a_headers_object_is_sent_in_its_own_order() {
    run_test(false, async {
        let wire = Wire::default();
        let ok = json!(["HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"]);
        let (server, _open) = serve(vec![json!([ok])], wire.clone()).await;
        let mut headers = fetch::Headers::default();
        for (name, value) in [("Zed", "2"), ("a", "1"), ("X-Key", "k"), ("__proto__", "x"), ("zed", " 3 "), ("Set-Cookie", "c"), ("set-cookie", "d"), ("7", "s")] {
            headers.append(name, value).unwrap();
        }
        headers.set("content-type", "text/csv").unwrap();
        let init = RequestInit { method: Some("POST".into()), headers: headers.into(), body: "x".into(), ..Default::default() };
        fetch::fetch(format!("http://127.0.0.1:{}/", server.port()), init).await.unwrap();
        let sent = wire.borrow()[0].borrow()[0].clone();
        let names: Vec<&str> = sent.split("\r\n").skip(1).take_while(|l| !l.is_empty()).filter(|l| !l.starts_with("host")).collect();
        assert_eq!(
            names,
            [
                "connection: keep-alive", "7: s", "Zed: 2, 3", "a: 1", "X-Key: k", "Set-Cookie: c, d", "content-type: text/csv", "accept: */*",
                "accept-language: *", "sec-fetch-mode: cors", "user-agent: node", "accept-encoding: gzip, deflate", "content-length: 1"
            ]
        );
        server.close();
    });
}

/// What `fetch` rejects with has no stack frames, so consoles print it in brackets, its cause as usual. The reason of the signal is the same
/// error still. Recorded with Node 24.22.1.
#[test]
fn a_rejection_of_fetch_prints_without_frames() {
    run_test(false, async {
        let (server, _open) = serve(vec![json!([[["end"]]])], Wire::default()).await;
        let url = format!("http://127.0.0.1:{}/", server.port());
        let e = fetch::fetch(&url, ()).await.unwrap_err();
        let printed: Vec<String> = format!("{e:?}").lines().map(|l| if l.contains("Port:") || l.contains("bytes") { l.split(": ").next().unwrap().to_owned() } else { l.to_owned() }).collect();
        assert_eq!(
            printed,
            [
                "[TypeError: fetch failed] {",
                "  [cause]: SocketError: other side closed",
                "      at <anonymous> {",
                "    code: 'UND_ERR_SOCKET',",
                "    socket: {",
                "      localAddress: '127.0.0.1',",
                "      localPort",
                "      remoteAddress: '127.0.0.1',",
                "      remotePort",
                "      remoteFamily: 'IPv4',",
                "      timeout: undefined,",
                "      bytesWritten",
                "      bytesRead",
                "    }",
                "  }",
                "}"
            ]
        );
        let stop = AbortController::new();
        let init = RequestInit { signal: Some(stop.signal()), ..Default::default() };
        stop.abort_with(Error::new("mine"));
        let e = fetch::fetch(&url, init).await.unwrap_err();
        assert_eq!(format!("{e:?}"), "[Error: mine]");
        assert!(e.same(&stop.signal().reason().unwrap()));
        server.close();
    });
}
