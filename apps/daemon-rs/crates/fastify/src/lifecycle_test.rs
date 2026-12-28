//! The scenes of `tests/oracle/lifecycle.mjs`, saying what they said there: loading, listening, closing, `inject`, WebSockets.
use crate::*;
use bytes::Bytes;
use rt::net::{ConnectOptions, ListenOptions, connect};
use rt::stream::Readable;
use rt::{Deferred, Error, Result, json, next_tick, spawn};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use ws::{ClientOptions, WebSocket};

use crate::golden_test::exchange;

/// What a scene said so far.
#[derive(Clone, Default)]
struct Say(Rc<RefCell<Vec<String>>>);
impl Say {
    fn say(&self, line: impl Into<String>) {
        self.0.borrow_mut().push(line.into());
    }
    #[track_caller]
    fn as_there(&self, scene: &str) {
        let mut all: Value = serde_json::from_str(include_str!("../tests/golden/lifecycle.json")).unwrap();
        let there: Vec<String> = serde_json::from_value(all[scene].take()).unwrap();
        assert_eq!(*self.0.borrow(), there);
    }
}
fn told(e: &Error) -> String {
    format!("{} {} {}", e.name(), e.code().unwrap_or("-"), e.message())
}
fn outcome<T>(r: Result<T>) -> String {
    r.map_or_else(|e| told(&e), |_| "fine".into())
}
/// `setImmediate`: what is ready runs first.
async fn turn() {
    rt::time::sleep(1).await;
}
fn get(path: &str, more: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: a\r\n{more}\r\n")
}
fn upgrade(path: &str) -> String {
    get(path, "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n")
}
const LOCAL: (u16, &str) = (0, "127.0.0.1");
const CLOSE: &str = "Connection: close\r\n";
/// A logger that says the lines `only` matches.
fn logger(say: &Say, only: fn(&str) -> bool) -> Option<LoggerOptions> {
    let say = say.clone();
    let write = move |line: &str| {
        let o: Value = json::parse(line).unwrap();
        let msg = o["msg"].as_str().unwrap_or_default();
        if only(msg) {
            let known = o.as_object().unwrap().iter().filter(|(k, _)| ["path", "reqId"].contains(&k.as_str()));
            say.say(format!("log {} {msg} {}", o["level"], Value::Object(known.map(|(k, v)| (k.clone(), v.clone())).collect())));
        }
    };
    Some(LoggerOptions { level: Level::Trace, stream: Some(Rc::new(write)), ..Default::default() })
}
fn hooked(app: &Fastify, name: &'static str, say: &Say) {
    let hook = |what: &'static str| {
        let say = say.clone();
        move |_: Fastify| {
            say.say(format!("{name} {what}"));
            async { Ok(()) }
        }
    };
    app.on_ready(hook("onReady")).on_listen(hook("onListen")).pre_close(hook("preClose"));
    let (say, own) = (say.clone(), app.clone());
    app.on_close(move |instance| {
        say.say(format!("{name} onClose {}", instance.is_same(&own)));
        async { Ok(()) }
    });
}
fn saying(say: &Say, what: &'static str) -> impl Fn(Fastify) -> std::future::Ready<Result<()>> + 'static {
    let say = say.clone();
    move |_| {
        say.say(what);
        std::future::ready(Ok(()))
    }
}
fn failing(message: &'static str) -> impl FnOnce(Fastify) -> std::future::Ready<Result<()>> + 'static {
    move |_| std::future::ready(Err(Error::new(message)))
}
/// A client from its opening to its end.
async fn talk(port: u16, path: &str, sends: &[(&'static str, bool)], who: Option<&str>) -> String {
    let heard: Rc<RefCell<Vec<String>>> = Rc::default();
    let headers = who.map(|w| [("x-who", w)]).into_iter().flatten().collect::<Vec<_>>();
    let socket = WebSocket::new(&format!("ws://127.0.0.1:{port}{path}"), ClientOptions { headers: headers.into(), ..Default::default() }).unwrap();
    let left = Cell::new(sends.len());
    let (h, s, sends) = (heard.clone(), socket.clone(), sends.to_vec());
    socket.on_open(move || {
        h.borrow_mut().push(format!("open {}", s.protocol()));
        for (text, binary) in &sends {
            if *binary { s.send(Bytes::from_static(text.as_bytes())) } else { s.send(*text) }.unwrap();
        }
    });
    let (h, s) = (heard.clone(), socket.clone());
    socket.on_message(move |data, binary| {
        h.borrow_mut().push(format!("{} {}", if binary { "binary" } else { "text" }, String::from_utf8_lossy(data)));
        left.set(left.get().wrapping_sub(1));
        if left.get() == 0 {
            s.close_with(4001, "enough").unwrap();
        }
    });
    let h = heard.clone();
    socket.on_error(move |e| h.borrow_mut().push(format!("error {}", e.message())));
    let (code, reason) = socket.closed().await;
    heard.borrow_mut().push(format!("close {code} {}", String::from_utf8_lossy(&reason)));
    heard.take().join("; ")
}

#[rt::test]
async fn plugins_load_in_turn() {
    let (say, app) = (Say::default(), Fastify::default());
    let s = say.clone();
    app.on_register(move |scope, options| {
        let of = |p: &str| if p.is_empty() { "/".to_string() } else { p.into() };
        s.say(format!("registering {} {}", options.prefix.as_deref().unwrap_or("-"), of(scope.prefix())));
    });
    let s = say.clone();
    app.on_route(move |r| {
        s.say(format!("route {} {} {} {}", r.method.join(","), r.url, r.route_path, if r.prefix.is_empty() { "-" } else { &r.prefix }));
        Ok(())
    });
    let s = say.clone();
    app.register_with(RegisterOptions::prefix("/one"), move |one| async move {
        s.say("one starts");
        let t = s.clone();
        one.register_with(RegisterOptions::prefix("/deep"), move |deep| async move {
            t.say(format!("deep {}", deep.prefix()));
            deep.get("/x", |_, _| async { Ok("x") });
            Ok(())
        });
        let t = s.clone();
        one.after(move |e| async move {
            t.say(format!("after deep {}", e.map_or("fine".into(), |e| told(&e))));
            Ok(())
        });
        turn().await;
        s.say("one ends");
        Ok(())
    });
    let (s, own) = (say.clone(), app.clone());
    app.register_plugin("shared", move |same| async move {
        s.say(format!("shared {}", same.is_same(&own)));
        Ok(())
    });
    let s = say.clone();
    app.after(move |_| async move {
        s.say("after shared");
        Ok(())
    });
    let s = say.clone();
    app.register(move |two| async move {
        s.say(format!("two {}", if two.prefix().is_empty() { "/" } else { two.prefix() }));
        two.get("/", |_, _| async { Ok("two") });
        Ok(())
    });
    say.say("declared");
    say.say(outcome(app.ready().await));
    say.say(outcome(app.ready().await));
    say.say(app.has_route("GET", "/one/deep/x").to_string());
    say.say(app.has_route("POST", "/one/deep/x").to_string());
    say.as_there("plugins load in turn");
}

#[rt::test]
async fn an_awaited_plugin_loads_now() {
    let (say, app) = (Say::default(), Fastify::default());
    app.register(saying(&say, "zero"));
    let s = say.clone();
    let done = app.register(move |one| async move {
        s.say("one");
        one.register(saying(&s, "inner"));
        Ok(())
    });
    done.await.unwrap();
    say.say("here");
    app.get("/a", |_, _| async { Ok("a") });
    app.register(saying(&say, "two")).await.unwrap();
    say.say(app.inject("/a").await.unwrap().body());
    say.as_there("an awaited plugin loads now");
}

#[rt::test]
async fn a_plugin_that_fails() {
    let (say, app) = (Say::default(), Fastify::default());
    app.register(|_| async { Err(Error::new("no database").with_code("E_DB")) });
    app.register(saying(&say, "never"));
    app.on_close(saying(&say, "onClose"));
    say.say(outcome(app.ready().await));
    say.say(outcome(app.ready().await));
    say.say(outcome(app.inject("/").await));
    say.say(outcome(app.listen(LOCAL).await));
    say.say(outcome(app.close().await));
    say.as_there("a plugin that fails");

    let (say, app) = (Say::default(), Fastify::default());
    app.register(failing("no database"));
    let s = say.clone();
    app.after(move |e| async move {
        s.say(format!("after {}", told(&e.unwrap())));
        Ok(())
    });
    app.register(saying(&say, "goes on"));
    say.say(outcome(app.ready().await));
    say.say(app.inject("/").await.unwrap().status_code.to_string());
    say.as_there("a plugin that fails, forgiven");

    let (say, app) = (Say::default(), Fastify::default());
    say.say(outcome(app.register(failing("no database")).await));
    say.say(outcome(app.ready().await));
    say.as_there("an awaited plugin that fails");
}

#[rt::test]
async fn what_never_ends_fails_the_start() {
    let options = || FastifyOptions { plugin_timeout: 40, ..Default::default() };
    let (say, app) = (Say::default(), Fastify::new(options()));
    app.register_plugin("stuck", |_| std::future::pending());
    let e = app.ready().await.unwrap_err();
    say.say(format!("{} {}", e.code().unwrap(), e.message()));
    say.as_there("a plugin that never ends");

    let (say, app) = (Say::default(), Fastify::new(options()));
    app.on_ready(|_| std::future::pending());
    say.say(outcome(app.ready().await));
    say.as_there("a hook that never ends");
}

#[rt::test]
async fn hooks_that_fail() {
    let failing = |say: &Say, line: &'static str, message: &'static str| {
        let say = say.clone();
        move |_: Fastify| {
            say.say(line);
            async move { Err(Error::new(message)) }
        }
    };
    let (say, app) = (Say::default(), Fastify::default());
    app.on_ready(failing(&say, "one", "not ready")).on_ready(saying(&say, "two"));
    say.say(outcome(app.ready().await));
    say.say(outcome(app.inject("/").await));
    say.as_there("a ready hook that fails");

    let (say, app) = (Say::default(), Fastify::default());
    app.on_close(failing(&say, "first", "first fails")).on_close(saying(&say, "second")).on_close(failing(&say, "third", "third fails"));
    app.ready().await.unwrap();
    say.say(outcome(app.close().await));
    say.as_there("close hooks that fail");
}

type Declare = Box<dyn Fn(&Fastify)>;
fn declare(app: &Fastify, methods: &[&str], options: RouteOptions, with_handler: bool) {
    let handler = with_handler.then(|| handler(|_, _| async { Ok(1) }));
    app.route(Route { method: methods.iter().map(|m| m.to_string()).collect(), url: "/a".into(), handler, options, ..Default::default() });
}
fn four_oh_four(app: &Fastify) {
    app.set_not_found_handler(|_, _| async { Ok(1) });
}
fn text_parser(app: &Fastify, kind: &str) {
    app.add_content_type_parser(kind, |_, _| async { Ok(json!(1)) });
}
#[rt::test]
async fn what_is_declared_wrong_fails_the_start() {
    let twice = |a: &'static str, b: &'static str| move |app: &Fastify| _ = app.get(a, |_, _| async { Ok(1) }).get(b, |_, _| async { Ok(1) });
    let one = |a: &'static str| move |app: &Fastify| _ = app.get(a, |_, _| async { Ok(1) });
    let wrong: Vec<Declare> = vec![
        Box::new(twice("/a", "/a")),
        Box::new(twice("/a", "/a/")),
        Box::new(twice("/a/:x", "/a/:y")),
        Box::new(one("a")),
        Box::new(one("/*/a")),
        Box::new(|app| declare(app, &["BREW"], RouteOptions::default(), true)),
        Box::new(|app| declare(app, &["GET", "BREW"], RouteOptions::default(), true)),
        Box::new(|app| declare(app, &["GET"], RouteOptions::default(), false)),
        Box::new(|app| declare(app, &["GET"], RouteOptions::body_limit(-1), true)),
        Box::new(|app| {
            four_oh_four(app);
            four_oh_four(app);
        }),
        Box::new(|app| _ = app.decorate_request("a").decorate_request("a")),
        Box::new(|app| {
            text_parser(app, "text/x");
            text_parser(app, "text/x");
        }),
        Box::new(|app| text_parser(app, "")),
        Box::new(|app| text_parser(app, "text/plain")),
        Box::new(|app| {
            app.register_with(RegisterOptions::prefix("/a"), |a| async move {
                four_oh_four(&a);
                four_oh_four(&a);
                Ok(())
            });
        }),
        Box::new(|app| {
            four_oh_four(app);
            app.register_with(RegisterOptions::prefix("/a"), |a| async move {
                four_oh_four(&a);
                Ok(())
            });
        }),
        Box::new(|app| {
            four_oh_four(app);
            app.register(|a| async move {
                four_oh_four(&a);
                Ok(())
            });
        }),
    ];
    let say = Say::default();
    for (i, declare) in wrong.iter().enumerate() {
        let app = Fastify::default();
        declare(&app);
        say.say(format!("{i} {}", outcome(app.ready().await)));
    }
    say.as_there("declared wrong");
}

#[rt::test]
async fn too_late() {
    let (say, app) = (Say::default(), Fastify::default());
    app.ready().await.unwrap();
    let s = say.clone();
    let caught = rt::tick::on_uncaught(move |e| s.say(told(e)));
    app.get("/late", |_, _| async { Ok(1) });
    app.on_request(|_, _| async { Ok(()) });
    app.on_close(|_| async { Ok(()) });
    app.set_error_handler(|_, _, _| async { Ok(()) });
    four_oh_four(&app);
    app.set_reply_serializer(|_, _| Ok(String::new()));
    app.decorate_request("late");
    text_parser(&app, "text/late");
    app.remove_content_type_parser("text/late");
    app.remove_all_content_type_parsers();
    say.say(outcome(app.register(|_| async { Ok(()) }).await));
    say.as_there("too late");
    let late = Route { method: vec!["GET".into()], url: "/late".into(), handler: Some(handler(|_, _| async { Ok(1) })), ..Default::default() };
    assert_eq!(app.try_route(late).unwrap_err().code(), Some("FST_ERR_INSTANCE_ALREADY_LISTENING"));
    caught.off();
}

#[rt::test]
async fn every_hook_of_a_life() {
    let (say, app) = (Say::default(), Fastify::default());
    hooked(&app, "root", &say);
    let s = say.clone();
    app.register(move |a| async move {
        hooked(&a, "a", &s);
        a.register(move |b| async move {
            hooked(&b, "b", &s);
            Ok(())
        });
        Ok(())
    });
    let s = say.clone();
    app.register_plugin("shared", move |same| async move {
        hooked(&same, "shared", &s);
        Ok(())
    });
    let (s, t) = (say.clone(), say.clone());
    app.server().on_listening(move || s.say("listening"));
    app.server().on_close(move || t.say("closed"));
    app.listen(LOCAL).await.unwrap();
    say.say("listen answered");
    say.say(outcome(app.close().await));
    say.say(outcome(app.close().await));
    say.as_there("every hook of a life");
}

#[rt::test]
async fn a_listen_hook_that_fails_is_logged() {
    let say = Say::default();
    let app = Fastify::new(FastifyOptions { logger: logger(&say, |m| !m.contains("Server listening")), ..Default::default() });
    let s = say.clone();
    app.on_listen(move |_| {
        s.say("one");
        async { Err(Error::new("listened badly")) }
    });
    app.on_listen(saying(&say, "two"));
    app.listen(LOCAL).await.unwrap();
    turn().await;
    app.close().await.unwrap();
    say.as_there("a listen hook that fails");
}

#[rt::test]
async fn closed_before_it_started() {
    let (say, app) = (Say::default(), Fastify::default());
    hooked(&app, "root", &say);
    app.register(saying(&say, "plugin"));
    say.say(outcome(app.close().await));
    say.say(outcome(app.ready().await));
    say.say(outcome(app.inject("/").await));
    say.say(outcome(app.listen(LOCAL).await));
    app.server().close().await.unwrap();
    say.as_there("closed before it started");
}

#[rt::test]
async fn listening_twice() {
    let (say, app) = (Say::default(), Fastify::default());
    let address = app.listen(LOCAL).await.unwrap();
    let port = app.server().port();
    say.say((address == format!("http://127.0.0.1:{port}") && app.listening_origin() == Some(address)).to_string());
    say.say(outcome(app.listen(LOCAL).await));
    let other = Fastify::default();
    let e = other.listen((port, "127.0.0.1")).await.unwrap_err();
    let syscall = e.prop("syscall").and_then(|v| v.as_str().map(str::to_string)).unwrap();
    say.say(format!("{} {} {syscall} {}", e.name(), e.code().unwrap(), e.message().replace(&port.to_string(), "port")));
    say.say(outcome(other.listen(LOCAL).await));
    app.close().await.unwrap();
    other.close().await.unwrap();
    say.say(outcome(app.listen(LOCAL).await));
    say.say(outcome(app.inject("/").await));
    say.as_there("listening twice");
}

#[rt::test]
async fn a_port_alone_is_localhost() {
    let app = Fastify::default();
    app.register_websocket().await.unwrap();
    app.get("/", |_, _| async { Ok("yes") });
    let origin = app.listen(0).await.unwrap();
    assert_eq!(app.listening_origin(), Some(origin));
    let port = app.server().port();
    for address in app.addresses() {
        let rt::net::Address::Tcp(at) = address else { panic!("{address:?}") };
        assert_eq!(at.port, port);
        let host = if at.address.contains(':') { format!("[{}]", at.address) } else { at.address };
        let socket = WebSocket::new(&format!("ws://{host}:{port}/"), ClientOptions::default()).unwrap();
        assert_eq!(socket.closed().await.0, 1005);
    }
    app.close().await.unwrap();
}

#[rt::test]
async fn a_unix_socket() {
    let say = Say::default();
    let dir = rt::testing::temp_dir("fastify-");
    let path = dir.join("s");
    let here = dir.path().to_string();
    let app = Fastify::new(FastifyOptions { logger: logger(&say, |m| m.contains("listening")), ..Default::default() });
    app.get("/who", |r, _| async move { Ok(json!({ "ip": r.ip(), "host": r.hostname() })) });
    let address = app.listen(ListenOptions { path: Some(path.clone()), ..Default::default() }).await.unwrap();
    say.say(address);
    say.say(app.listening_origin().unwrap());
    let socket = connect(ConnectOptions { path: Some(path.clone()), ..Default::default() });
    let got: Rc<RefCell<Vec<u8>>> = Rc::default();
    let (kept, closed) = (got.clone(), Deferred::new());
    socket.on_data(move |c| kept.borrow_mut().extend_from_slice(c));
    let close = closed.clone();
    socket.once_close(move || _ = close.resolve(()));
    socket.write(get("/who", CLOSE));
    closed.promise().await;
    say.say(rt::re!(r"\r\nDate: [^\r]*").replace(&String::from_utf8_lossy(&got.borrow()), "\r\nDate: now"));
    app.close().await.unwrap();
    say.say(std::path::Path::new(&path).exists().to_string());
    say.0.borrow_mut().iter_mut().for_each(|l| *l = l.replace(&here, ""));
    say.as_there("a unix socket");
}

#[rt::test]
async fn closing_waits_for_the_answers() {
    let (say, app) = (Say::default(), Fastify::default());
    let (arrived, answer) = (Deferred::<()>::new(), Deferred::<String>::new());
    let (a, b) = (arrived.clone(), answer.clone());
    app.get("/slow", move |_, _| {
        let (a, b) = (a.clone(), b.promise());
        async move {
            a.resolve(());
            Ok(b.await)
        }
    });
    app.get("/quick", |_, _| async { Ok("quick") });
    app.pre_close(saying(&say, "preClose"));
    app.on_close(saying(&say, "onClose"));
    app.listen(LOCAL).await.unwrap();
    let port = app.server().port();
    let idle = connect(ConnectOptions { port, host: Some("127.0.0.1".into()), ..Default::default() });
    let (heard, gone) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (h, g) = (heard.clone(), gone.clone());
    idle.on_data(move |_| _ = h.resolve(()));
    idle.once_close(move || _ = g.resolve(()));
    idle.write(get("/quick", ""));
    heard.promise().await;
    let slow = spawn(async move { exchange(port, &(get("/slow", "") + &get("/quick", CLOSE))).await });
    arrived.promise().await;
    let closing = app.close();
    gone.promise().await;
    say.say("the idle one is gone");
    answer.resolve("at last".into());
    let got = slow.await;
    let closed = outcome(closing.await);
    // Whether the client's end or the server's is noticed first is the kernel's to say.
    let at = say.0.borrow().iter().position(|l| l == "onClose").unwrap() + 1;
    assert_eq!(say.0.borrow().len(), at);
    say.say(got);
    say.say(closed);
    say.as_there("closing waits for the answers");
}

#[rt::test]
async fn asked_while_closing() {
    let (say, app) = (Say::default(), Fastify::default());
    app.get("/", |_, _| async { Ok("yes") });
    let (entered, leave) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (e, l) = (entered.clone(), leave.clone());
    app.pre_close(move |_| {
        let (e, l) = (e.clone(), l.promise());
        async move {
            e.resolve(());
            l.await;
            Ok(())
        }
    });
    app.listen(LOCAL).await.unwrap();
    let port = app.server().port();
    let closing = app.close();
    entered.promise().await;
    say.say(exchange(port, &get("/", CLOSE)).await);
    say.say(exchange(port, &get("/none", "")).await);
    leave.resolve(());
    closing.await.unwrap();
    say.as_there("asked while closing");
}

#[rt::test]
async fn inject_takes_its_turn() {
    let (say, app) = (Say::default(), Fastify::default());
    let s = say.clone();
    app.get("/:n", move |r, _| {
        s.say(format!("handler {}", r.param("n")));
        async move { Ok(r.param("n").to_string()) }
    });
    let one = app.inject("/1");
    say.say("asked");
    let two = app.inject("/2");
    app.get("/declared/after", |_, _| async { Ok("too") });
    say.say(two.await.unwrap().body());
    say.say(one.await.unwrap().body());
    say.say(app.inject("/declared/after").await.unwrap().body());
    say.as_there("inject takes its turn");

    // One nobody waits for runs all the same.
    let (app, asked) = (Fastify::default(), Rc::new(Cell::new(false)));
    let seen = asked.clone();
    app.get("/", move |_, _| {
        seen.set(true);
        async { Ok(()) }
    });
    app.ready().await.unwrap();
    app.inject("/").detach();
    turn().await;
    turn().await;
    assert!(asked.get());
}

/// What a handler set going without a wait for it ends before whoever asked goes on, as `process.nextTick` has it: a cancelled run is
/// over in the next answer.
#[rt::test]
async fn inject_answers_after_what_the_handler_set_going() {
    let (app, hops) = (Fastify::default(), Rc::new(Cell::new(0)));
    let done = hops.clone();
    app.post("/cancel", move |_, _| {
        let done = done.clone();
        rt::spawn(async move {
            for _ in 0..12 {
                rt::promise::after_microtasks(1).await;
                done.set(done.get() + 1);
            }
        })
        .detach();
        async { Ok("cancelled") }
    });
    app.ready().await.unwrap();
    // A task among the others: the test's own future waits for all of them anyway.
    let seen = rt::spawn(async move {
        app.inject(Inject::post("/cancel")).await.unwrap();
        hops.get()
    });
    assert_eq!(seen.await, 12);
}

#[rt::test]
async fn inject_says_who_asks() {
    let (say, app) = (Say::default(), Fastify::default());
    app.add_content_type_parser("*", |_, payload| async move { payload.collect_text().await.map(Value::from) });
    app.all("/x", |r, _| async move {
        let headers: serde_json::Map<String, Value> = r.headers().iter().map(|(k, v)| (k.to_string(), v.to_string().into())).collect();
        Ok(json!({ "method": r.method(), "url": r.url(), "query": r.query().to_value(), "headers": headers, "ip": r.ip(), "host": r.hostname(), "body": r.body_value() }))
    });
    let post = || Inject::post("/x");
    let asks: Vec<Inject> = vec![
        "/x".into(),
        Inject::get("/x?a=1").query("b", "2 3").query("c", "ñ&"),
        Inject::get("/x").cookie("a", "1").cookie("b", "a b;").header("cookie", "z=0"),
        Inject::get("/x").cookie("a", "1"),
        Inject::get("http://example.com:8080/x?q=1"),
        Inject::get("http://example.com/x"),
        Inject::get("/x").authority("me.example").remote_address("10.1.2.3"),
        Inject::get("/x").header("host", "mine").header("User-Agent", "test").header("X-Number", 3),
        post().payload(json!({ "a": "ñ" })),
        post().payload("plain").header("content-type", "text/x"),
        post().payload(Bytes::from_static(b"bytes")).header("content-type", "a/b").header("content-length", "5"),
        post().payload(Readable::from_chunks(vec!["one ", "two"])).header("content-type", "a/b"),
        Inject::put("/x").payload("").header("content-type", "a/b"),
    ];
    for ask in asks {
        say.say(app.inject(ask).await.unwrap().body());
    }
    say.as_there("inject says who asks");
}

#[rt::test]
async fn a_client_that_leaves() {
    let (say, app) = (Say::default(), Fastify::default());
    let (started, over) = (Deferred::<()>::new(), Deferred::<()>::new());
    let (s, o) = (say.clone(), over.clone());
    app.on_request_abort(move |r| {
        s.say(format!("aborted {}", r.url()));
        o.resolve(());
        async { Ok(()) }
    });
    let (s, b) = (say.clone(), started.clone());
    app.on_request(move |r, _| {
        s.say(format!("request {}", r.url()));
        b.resolve(());
        async { Ok(()) }
    });
    let s = say.clone();
    app.on_response(move |_, _| {
        s.say("response");
        async { Ok(()) }
    });
    app.post("/up", |_, _| async { Ok("never") });
    app.listen(LOCAL).await.unwrap();
    let socket = connect(ConnectOptions { port: app.server().port(), host: Some("127.0.0.1".into()), ..Default::default() });
    socket.write("POST /up HTTP/1.1\r\nHost: a\r\nContent-Type: application/json\r\nContent-Length: 10\r\n\r\n12");
    started.promise().await;
    turn().await;
    socket.destroy();
    over.promise().await;
    app.close().await.unwrap();
    say.as_there("a client that leaves");
}

#[rt::test(paused)]
async fn a_connection_that_stays_silent() {
    let (say, app) = (Say::default(), Fastify::new(FastifyOptions { connection_timeout: 40, ..Default::default() }));
    // A paused clock stands still while a blocking call runs: no silence passes before the request is in, and then all of it at once.
    let (request_in, awaited) = std::sync::mpsc::channel::<()>();
    let held = rt::runtime::blocking(move || {
        _ = awaited.recv();
        Ok(())
    });
    spawn(held).detach();
    let s = say.clone();
    app.on_timeout(move |r, _| {
        s.say(format!("timeout {}", r.url()));
        async { Ok(()) }
    });
    app.get("/never", move |_, _| {
        _ = request_in.send(());
        async { Ok(Payload::Pending) }
    });
    app.listen(LOCAL).await.unwrap();
    say.say(exchange(app.server().port(), &get("/never", "")).await);
    app.close().await.unwrap();
    say.as_there("a connection that stays silent");
}

#[rt::test]
async fn a_reply_taken_over() {
    let (say, app) = (Say::default(), Fastify::default());
    let s = say.clone();
    app.on_send(move |_, _, _| {
        s.say("onSend");
        async { Ok(()) }
    });
    let s = say.clone();
    app.on_response(move |_, reply| {
        s.say(format!("onResponse {}", reply.sent()));
        async { Ok(()) }
    });
    let s = say.clone();
    app.get("/raw", move |_, reply| {
        let s = s.clone();
        async move {
            reply.header("x-lost", "1");
            let hijacked = Rc::new(Cell::new(false));
            let seen = hijacked.clone();
            reply.on_hijack(move || seen.set(true));
            reply.hijack();
            assert!(hijacked.get());
            s.say(format!("sent {}", reply.sent()));
            reply.raw().write_head(202, [("X-Raw", "1"), ("Connection", "close")])?;
            reply.raw().end_with("by hand");
            Ok(())
        }
    });
    let by_hand = |text: &'static str| {
        move |reply: &Reply| -> Result<()> {
            reply.hijack();
            reply.raw().set_header("Connection", "close")?;
            reply.raw().end_with(text);
            Ok(())
        }
    };
    let (early, before, s) = (by_hand("early"), by_hand("before"), say.clone());
    let options = RouteOptions::default().on_request(move |_, reply| std::future::ready(early(&reply)));
    app.get_with("/early", options, move |_, _| {
        s.say("not here");
        async { Ok(()) }
    });
    app.get("/fails", move |_, reply| std::future::ready(before(&reply).and_then(|()| Err::<(), _>(Error::new("after the hijack")))));
    app.listen(LOCAL).await.unwrap();
    for path in ["/raw", "/early", "/fails"] {
        say.say(exchange(app.server().port(), &get(path, "")).await);
    }
    app.close().await.unwrap();
    say.as_there("a reply taken over");
}

fn ws_options() -> ws::ServerOptions {
    ws::ServerOptions { max_payload: Some(64), ..Default::default() }
}
#[rt::test]
async fn websocket_handshakes() {
    let say = Say::default();
    let wanted = |m: &str| ["websocket", "refused", "broken", "function"].iter().any(|w| m.contains(w));
    let app = Fastify::new(FastifyOptions { logger: logger(&say, wanted), ..Default::default() });
    app.register_websocket_with(ws_options()).await.unwrap();
    let s = say.clone();
    app.on_request(move |r, reply| {
        s.say(format!("onRequest {} ws={}", r.url(), r.ws()));
        async move {
            match r.url().as_str() {
                "/denied" => reply.code(401).send(json!({ "error": "who" })),
                "/refused" => Err(Error::new("refused").with_prop("statusCode", 403)),
                _ => Ok(Payload::Undefined),
            }
        }
    });
    let s = say.clone();
    app.on_response(move |r, reply| {
        s.say(format!("onResponse {} {} ws={}", r.url(), reply.status_code(), r.ws()));
        async { Ok(()) }
    });
    app.get_ws("/echo", |socket, _| {
        let s = socket.clone();
        socket.on_message(move |data, _| s.send(format!("you said {}", String::from_utf8_lossy(data))).unwrap());
        async { Ok(()) }
    });
    for path in ["/denied", "/refused"] {
        let s = say.clone();
        app.get_ws(path, move |_, _| {
            s.say("not here");
            async { Ok(()) }
        });
    }
    app.get("/plain", |_, _| async { Ok("plain") });
    let ws = ws_handler(|socket, _| async move { socket.close_with(4002, "socket") });
    app.route(Route { method: vec!["GET".into()], url: "/both".into(), handler: Some(handler(|_, _| async { Ok("both") })), ws_handler: Some(ws), ..Default::default() });
    app.listen(LOCAL).await.unwrap();
    let port = app.server().port();
    let asks = [
        get("/echo", CLOSE),
        get("/echo", CLOSE).replace("GET", "HEAD"),
        get("/both", CLOSE),
        get("/plain", CLOSE),
        upgrade("/denied"),
        upgrade("/refused"),
        upgrade("/missing"),
        upgrade("/echo").replace("Version: 13", "Version: 7"),
        upgrade("/echo").replace("dGhl", ""),
    ];
    for ask in asks {
        say.say(exchange(port, &ask).await);
        turn().await;
    }
    say.say(talk(port, "/echo", &[("hi", false)], None).await);
    say.say(talk(port, "/plain", &[], None).await);
    say.say(talk(port, "/both", &[], None).await);
    app.close().await.unwrap();
    say.as_there("websocket handshakes");
}

#[rt::test]
async fn websocket_conversations() {
    let say = Say::default();
    let wanted = |m: &str| ["websocket", "broken", "size"].iter().any(|w| m.contains(w));
    let app = Fastify::new(FastifyOptions { logger: logger(&say, wanted), ..Default::default() });
    app.register_websocket_with(ws_options());
    // Which end hears first that both closed is chance: the server's side is told at the end.
    let server = Say::default();
    let s = server.clone();
    app.register_with(RegisterOptions::prefix("/s"), move |scope| async move {
        scope.pre_handler(|r, _| {
            r.set("who", r.header("x-who").unwrap_or("nobody".into()));
            async { Ok(()) }
        });
        scope.get_ws("/echo/:room", move |socket, r| {
            let s = s.clone();
            async move {
                let q = r.query_str("q").unwrap_or("undefined".into());
                socket.send(format!("{} in {} q={q} {}", r.get::<String>("who").unwrap(), r.param("room"), r.ws()))?;
                let this = socket.clone();
                socket.on_message(move |data, binary| if binary { this.send(data.clone()) } else { this.send(String::from_utf8_lossy(data).to_string()) }.unwrap());
                socket.on_close(move |code, reason| s.say(format!("server close {code} {}", String::from_utf8_lossy(reason))));
                Ok(())
            }
        });
        scope.get_ws("/leaves", |socket, _| async move { socket.close_with(1008, "go") });
        scope.get_ws("/breaks", |_, _| async {
            turn().await;
            Err(Error::new("broken"))
        });
        scope.get("/plain", |_, _| async { Ok("plain") });
        Ok(())
    });
    app.listen(LOCAL).await.unwrap();
    let port = app.server().port();
    say.say(talk(port, "/s/echo/one?q=1", &[("hi", false), ("raw", true), ("ñ", false)], Some("me")).await);
    turn().await;
    let long: &'static str = "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";
    assert_eq!(long.len(), 65);
    say.say(talk(port, "/s/echo/%C3%B1", &[(long, false)], None).await);
    say.say(talk(port, "/s/leaves", &[], None).await);
    say.say(talk(port, "/s/breaks", &[], None).await);
    say.say(talk(port, "/s/plain", &[], None).await);
    say.say(talk(port, "/s/none", &[], None).await);
    turn().await;
    let opened = WebSocket::new(&format!("ws://127.0.0.1:{port}/s/echo/last"), ClientOptions::default()).unwrap();
    opened.next_message().await.unwrap();
    let wss = app.websocket_server().unwrap();
    say.say(format!("clients {}", wss.clients().len()));
    let over = Deferred::<()>::new();
    let end = over.clone();
    wss.on_close(move || _ = end.resolve(()));
    let closing = app.close();
    say.say(format!("client close {}", opened.closed().await.0));
    over.promise().await;
    say.say(outcome(closing.await));
    say.0.borrow_mut().append(&mut server.0.borrow_mut());
    say.as_there("websocket conversations");
}

#[rt::test]
async fn websocket_routes_declared_wrong() {
    let say = Say::default();
    for (methods, with_handler) in [(vec!["POST"], true), (vec!["GET", "HEAD"], true), (vec!["GET"], false)] {
        let app = Fastify::default();
        app.register_websocket().await.unwrap();
        let ws = with_handler.then(|| ws_handler(|_, _| async { Ok(()) }));
        let route = Route { method: methods.into_iter().map(String::from).collect(), url: "/a".into(), websocket: true, ws_handler: ws, ..Default::default() };
        say.say(outcome(app.try_route(route)));
    }
    say.as_there("websocket routes declared wrong");
}

/// `inject` takes a body of any size: no connection is there to make a stream wait for `drain`.
#[rt::test]
async fn inject_takes_a_streamed_body_past_every_buffer() {
    let app = Fastify::default();
    app.get("/", |_, reply| async move { reply.send(Readable::from_chunks((0..8).map(|_| vec![7u8; 64 * 1024]))) });
    let response = app.inject(Inject::get("/")).await.unwrap();
    assert_eq!(response.raw_payload.len(), 8 * 64 * 1024);
}
