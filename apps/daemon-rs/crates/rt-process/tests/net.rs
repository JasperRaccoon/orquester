//! The scenarios of `oracle/net.mjs`, against what Node did (`golden/net.json`), and `isIP` / `BlockList` vectors.
use rt_core::abort::AbortController;
use rt_core::promise::{Deferred, Promise};
use rt_core::runtime::run_test;
use rt_core::{Error, Result};
use rt_process::net::*;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

struct Dir(std::path::PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("rt-net-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Self(d)
    }
    fn at(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
    /// With the directory, and `port`, replaced as the oracle does.
    fn clean(&self, v: Value, port: u16) -> Value {
        let mut t = v.to_string().replace(&*self.0.to_string_lossy(), "<dir>");
        if port > 0 {
            t = t.replace(&format!("\"port\":{port}"), "\"port\":\"<port>\"").replace(&format!(":{port}"), ":<port>");
        }
        serde_json::from_str(&t).unwrap()
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn shown(e: &Error) -> Value {
    let mut out = json!({ "name": e.name(), "message": e.message(), "code": e.code() });
    for k in ["errno", "syscall", "address", "port"] {
        if let Some(v) = e.prop(k) {
            out[k] = v.clone();
        }
    }
    if let Some(all) = e.errors() {
        out["errors"] = all.iter().map(Error::message).collect();
    }
    out
}
async fn listen_error(o: impl Into<ListenOptions>) -> Value {
    let s = create_server(ServerOptions::default(), |_| ());
    match s.listen(o).await {
        Ok(()) => "listening".into(),
        Err(e) => shown(&e),
    }
}
async fn connect_error(o: impl Into<ConnectOptions>) -> Value {
    let s = connect(o);
    let log: Rc<RefCell<Vec<Value>>> = Rc::default();
    let (l, c) = (log.clone(), s.clone());
    s.on_connect(move || {
        l.borrow_mut().push("connect".into());
        c.destroy();
    });
    let l = log.clone();
    s.on_error(move |e| l.borrow_mut().push(shown(e)));
    closed(&s).await;
    log.borrow_mut().push(json!(["close", s.errored().is_some()]));
    log.take().into()
}
fn closed(s: &Socket) -> Promise<()> {
    let d = Deferred::new();
    let p = d.promise();
    if s.closed() {
        // Its event is due by the next turn of the loop, if it has not come yet.
        let d = d.clone();
        rt_core::spawn(async move {
            tokio::task::yield_now().await;
            rt_core::time::sleep(1).await;
            d.resolve(());
        })
        .detach();
    }
    s.once_close(move || {
        d.resolve(());
    });
    p
}
fn golden() -> Value {
    serde_json::from_str(include_str!("golden/net.json")).unwrap()
}

#[test]
fn errors_read_as_nodes() {
    run_test(false, async {
        let (g, d) = (golden(), Dir::new("errors"));
        let check = |name: &str, got: Value, port: u16| assert_eq!(d.clean(got, port), g[name], "{name}");
        let long = format!("/tmp/{}", "x".repeat(120));
        std::fs::write(d.at("file"), "").unwrap();
        check("listenMissingDir", listen_error(&d.at("no/a.sock")).await, 0);
        check("listenTaken", listen_error(&d.at("file")).await, 0);
        check("listenLong", listen_error(&long).await, 0);
        check("listenForeign", listen_error((0, "8.8.8.8")).await, 0);
        check("connectMissing", connect_error(&d.at("nope.sock")).await, 0);
        check("connectNotASocket", connect_error(&d.at("file")).await, 0);
        check("connectLong", connect_error(&long).await, 0);
        check("connectPortZero", connect_error((0, "127.0.0.1")).await, 0);
        let s = create_server(ServerOptions::default(), |_| ());
        s.listen((0, "127.0.0.1")).await.unwrap();
        let port = s.port();
        check("listenInUse", listen_error((port, "127.0.0.1")).await, port);
        let mut address = serde_json::to_value(s.address()).unwrap();
        address["listening"] = s.listening().into();
        check("address", address, port);
        assert_eq!(s.listen(0).await.unwrap_err().code(), Some("ERR_SERVER_ALREADY_LISTEN"));
        s.close().await.unwrap();
        check("afterClose", json!([s.address(), s.listening()]), 0);
        check("closeTwice", shown(&s.close().await.unwrap_err()), 0);
        // Bound on both families and never listening: nothing answers there, and no server of a parallel test is given the port.
        let held = tokio::net::TcpSocket::new_v6().unwrap();
        held.bind("[::]:0".parse().unwrap()).unwrap();
        let port = held.local_addr().unwrap().port();
        check("connectRefused", connect_error((port, "127.0.0.1")).await, port);
        let both = Rc::new(|_, _| {
            let one = |address: &str, family| rt_process::dns::LookupAddress { address: address.into(), family };
            Box::pin(async move { Ok(vec![one("::1", 6), one("127.0.0.1", 4)]) }) as rt_core::LocalBoxFuture<_>
        }) as rt_process::dns::LookupFunction;
        check("connectRefusedBoth", connect_error(ConnectOptions { port, host: Some("localhost".into()), lookup: Some(both), ..Default::default() }).await, port);
        check("badPort", shown(&rt_process::net::port(99999).unwrap_err()), 0);
        let ac = AbortController::new();
        let c = connect(ConnectOptions { signal: Some(ac.signal()), ..ConnectOptions::from(&d.at("nope.sock")) });
        let failed = Deferred::new();
        let error = failed.promise();
        c.on_error(move |e| {
            failed.resolve(shown(e));
        });
        ac.abort_with(Error::new("why"));
        check("abort", error.await, 0);
    });
}

type Log = Rc<RefCell<Vec<String>>>;
struct Pair {
    server: Server,
    client: Socket,
    accepted: Socket,
    log: Log,
}
async fn pair(d: &Dir, server: ServerOptions, client: ConnectOptions) -> Pair {
    let (got, log) = (Deferred::new(), Log::default());
    let g = got.clone();
    let server = create_server(server, move |s| {
        g.resolve(s.clone());
    });
    server.listen(d.at("p.sock")).await.unwrap();
    let client = connect(ConnectOptions { path: Some(d.at("p.sock")), ..client });
    let accepted = got.promise().await;
    for (name, s) in [("client", &client), ("server", &accepted)] {
        let text: Rc<RefCell<String>> = Rc::default();
        let t = text.clone();
        s.on_text(move |c| t.borrow_mut().push_str(c));
        let add = |f: Box<dyn Fn() -> String>| {
            let log = log.clone();
            move || log.borrow_mut().push(f())
        };
        s.on_end(add(Box::new(move || format!("{name} end {}", text.borrow()))));
        s.on_finish(add(Box::new(move || format!("{name} finish"))));
        let l = log.clone();
        s.on_error(move |e| l.borrow_mut().push(format!("{name} error {}", e.message())));
        let me = s.downgrade();
        s.on_close(add(Box::new(move || format!("{name} close {}", me.upgrade().is_some_and(|s| s.errored().is_some())))));
    }
    if client.connecting() {
        let up = Deferred::new();
        let p = up.promise();
        client.once_connect(move || {
            up.resolve(());
        });
        p.await;
    }
    Pair { server, client, accepted, log }
}
impl Pair {
    async fn both(&self) {
        closed(&self.client).await;
        closed(&self.accepted).await;
    }
    fn sorted(&self) -> Vec<String> {
        let mut l = self.log.borrow().clone();
        l.sort();
        l
    }
}
fn states(s: &Socket) -> Value {
    json!([s.ready_state(), s.readable(), s.writable(), s.destroyed()])
}

#[test]
fn connections_live_and_end_as_nodes() {
    run_test(false, async {
        let (g, d) = (golden(), Dir::new("pairs"));
        let p = pair(&d, Default::default(), Default::default()).await;
        p.accepted.end_with("bye");
        let before = states(&p.client);
        p.both().await;
        assert_eq!(json!([before, p.sorted(), states(&p.client), p.client.bytes_read(), p.accepted.bytes_written()]), g["serverEnds"]);
        let refused = Deferred::new();
        let error = refused.promise();
        p.client.write_cb("later", move |r| {
            refused.resolve(r.unwrap_err());
        });
        assert_eq!(error.await.message(), "This socket has been ended by the other party");
        p.server.close().await.unwrap();

        let p = pair(&d, ServerOptions { allow_half_open: true, ..Default::default() }, ConnectOptions { allow_half_open: true, ..Default::default() }).await;
        p.client.end_with("question");
        p.accepted.once(rt_fs::stream::Event::End).await.unwrap();
        let mid = [states(&p.client), states(&p.accepted)];
        p.accepted.end_with("answer");
        p.both().await;
        assert_eq!(json!([mid, p.sorted()]), g["halfOpen"]);
        p.server.close().await.unwrap();

        let p = pair(&d, Default::default(), Default::default()).await;
        p.accepted.destroy();
        let (log, c) = (p.log.clone(), p.client.clone());
        p.client.on_end(move || {
            let l = log.clone();
            let wrote = c.write_cb("late", move |r| l.borrow_mut().push(format!("callback {}", r.err().and_then(|e| e.code().map(String::from)).unwrap_or("ok".into()))));
            log.borrow_mut().push(format!("wrote {wrote}"));
        });
        p.both().await;
        assert_eq!(json!(p.sorted()), g["writeAfterEnd"]);
        p.server.close().await.unwrap();

        let p = pair(&d, Default::default(), Default::default()).await;
        let end = p.server.close();
        let refused = d.clean(connect_error(&d.at("p.sock")).await, 0);
        let during = json!([p.server.listening(), refused]);
        assert!(!end.is_settled());
        p.client.destroy();
        end.await.unwrap();
        assert_eq!(json!([during, true]), g["closeWaits"]);

        let p = pair(&d, Default::default(), ConnectOptions { timeout: Some(30), ..Default::default() }).await;
        let (log, c) = (p.log.clone(), p.client.clone());
        p.client.on_timeout(move || {
            log.borrow_mut().push(format!("timeout {}", c.destroyed()));
            c.destroy();
        });
        p.both().await;
        assert_eq!(json!(p.sorted()), g["timeout"]);
        p.server.close().await.unwrap();
    });
}

/// An echo of far more than any buffer holds, with a reader that keeps pausing.
#[test]
fn backpressure_loses_nothing() {
    run_test(false, async {
        let server = create_server(ServerOptions::default(), |s| {
            s.pipe(s);
        });
        server.listen((0, "127.0.0.1")).await.unwrap();
        let client = connected((server.port(), "127.0.0.1")).await.unwrap();
        assert_eq!(client.remote().map(|a| a.port), Some(server.port()));
        client.set_no_delay(true);
        client.set_keep_alive(true, 1000);
        let sent: Vec<u8> = (0..12_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let got: Rc<RefCell<Vec<u8>>> = Rc::default();
        let (g, c) = (got.clone(), client.clone());
        client.on_data(move |chunk| {
            g.borrow_mut().extend_from_slice(chunk);
            c.pause();
            let c = c.clone();
            rt_core::next_tick(move || c.resume());
        });
        client.write(&sent[..]);
        client.end();
        closed(&client).await;
        assert!(*got.borrow() == sent, "{} of {} bytes", got.borrow().len(), sent.len());
        assert_eq!((client.bytes_read(), client.bytes_written()), (sent.len() as u64, sent.len() as u64));
        server.close().await.unwrap();
    });
}

#[test]
fn a_reset_reaches_the_other_end() {
    run_test(false, async {
        let server = create_server(ServerOptions::default(), |s| {
            let me = s.clone();
            s.once_data_fn(move |_| me.reset_and_destroy());
        });
        server.listen((0, "127.0.0.1")).await.unwrap();
        let client = connected((server.port(), "127.0.0.1")).await.unwrap();
        client.resume();
        client.write("x");
        let e: Result<()> = client.once(rt_fs::stream::Event::Close).await;
        let e = e.unwrap_err();
        assert_eq!((e.message(), e.code()), ("read ECONNRESET", Some("ECONNRESET")));
        server.close().await.unwrap();
    });
}

/// What was written before the connection was there goes out with it: a failure then ends the socket, not the process.
#[test]
fn a_peer_gone_at_the_connect_fails_what_waited() {
    let d = Dir::new("gone");
    run_test(false, async {
        let path = d.at("s.sock");
        let listener = RefCell::new(Some(std::os::unix::net::UnixListener::bind(&path).unwrap()));
        let client = connect(path.as_str());
        client.write("one");
        client.write("two");
        client.once_connect(move || drop(listener.take()));
        let ended: Result<()> = client.once(rt_fs::stream::Event::Close).await;
        assert!(matches!(ended.unwrap_err().code(), Some("EPIPE" | "ECONNRESET")));
    });
}

/// The peer sees the end as soon as the socket is destroyed, though a read was waiting on it.
#[test]
fn destroy_closes_the_descriptor_at_once() {
    run_test(false, async {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let s = Socket::from_stream(tokio::net::UnixStream::from_std(ours).unwrap(), SocketOptions::default());
        s.resume();
        rt_core::promise::tick().await;
        rt_core::promise::tick().await;
        s.destroy();
        theirs.set_nonblocking(true).unwrap();
        assert_eq!(std::io::Read::read(&mut &theirs, &mut [0; 1]).unwrap(), 0);
    });
}

#[test]
fn every_address_by_default_and_by_name() {
    run_test(false, async {
        let server = create_server(ServerOptions::default(), |s| {
            s.end_with("hi");
        });
        server.listen(0).await.unwrap();
        let shown = server.address_info().unwrap();
        assert!(matches!((shown.address.as_str(), shown.family.as_str()), ("::", "IPv6") | ("0.0.0.0", "IPv4")));
        let c = connected((server.port(), "localhost")).await.unwrap();
        assert_eq!(c.collect_text().await.unwrap(), "hi");
        server.close().await.unwrap();
        server.listen((0, "localhost")).await.unwrap();
        assert!(["127.0.0.1", "::1"].contains(&server.address_info().unwrap().address.as_str()));
        server.close().await.unwrap();
    });
}

/// `new net.Socket({ fd })`: the end of a connection this process was handed.
#[test]
fn a_socket_from_a_descriptor() {
    run_test(false, async {
        use std::os::fd::IntoRawFd;
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let open = |end: std::os::unix::net::UnixStream| Socket::from_fd(end.into_raw_fd(), SocketOptions::default()).unwrap();
        let (ours, theirs) = (open(ours), open(theirs));
        ours.end_with("ping");
        assert_eq!(theirs.collect_text().await.unwrap(), "ping");
        assert_eq!(Socket::from_fd(i32::MAX, SocketOptions::default()).err().unwrap().code(), Some("EBADF"));
    });
}

#[test]
fn ip_vectors() {
    let g: Value = serde_json::from_str(include_str!("golden/ip.json")).unwrap();
    for pair in g["isIP"].as_array().unwrap() {
        let s = pair[0].as_str().unwrap();
        assert_eq!(is_ip(s) as u64, pair[1].as_u64().unwrap(), "{s:?}");
    }
    let family = |v: &Value| if v == "ipv6" { Family::Ipv6 } else { Family::Ipv4 };
    for l in g["lists"].as_array().unwrap() {
        let list = BlockList::new();
        for r in l["rules"].as_array().unwrap() {
            let t = |i: usize| r[i].as_str().unwrap();
            match t(0) {
                "address" => list.add_address(t(1), family(&r[2])).unwrap(),
                _ => list.add_subnet(t(1), r[2].as_u64().unwrap() as u8, family(&r[3])).unwrap(),
            }
        }
        for c in l["checks"].as_array().unwrap() {
            assert_eq!(list.check(c[0].as_str().unwrap(), family(&c[1])), c[2] == true, "{} {c}", l["rules"]);
        }
    }
}
