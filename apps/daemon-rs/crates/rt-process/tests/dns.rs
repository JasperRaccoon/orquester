//! The resolver against the replies `oracle/dns.mjs` recorded: the same results Node gave (`golden/dns.json`).
use rt_core::Error;
use rt_core::runtime::run_test;
use rt_process::dns::*;
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn shown(e: &Error) -> Value {
    let mut out = json!({ "name": e.name(), "message": e.message(), "code": e.code() });
    for k in ["syscall", "hostname"] {
        if let Some(v) = e.prop(k) {
            out[k] = v.clone();
        }
    }
    out
}
fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}
/// The recorded reply to `q`, with its id.
fn reply(replies: &Value, q: &[u8], over: &str) -> Option<Vec<u8>> {
    let (mut labels, mut i) = (vec![], 12);
    while q[i] != 0 {
        labels.push(String::from_utf8(q[i + 1..i + 1 + q[i] as usize].to_vec()).unwrap());
        i += 1 + q[i] as usize;
    }
    let key = format!("{}/{}", labels.join("."), q[i + 2]).to_lowercase();
    let hex = replies[&key][over].as_str()?;
    Some([&q[..2], &unhex(hex)].concat())
}
/// Serves the replies over UDP and TCP; the address, and how many questions came.
async fn serve(replies: Value) -> (String, Rc<Cell<u32>>) {
    // A free UDP port may be taken over TCP: the next one, until both are free.
    let (udp, tcp) = loop {
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        match tokio::net::TcpListener::bind(udp.local_addr().unwrap()).await {
            Ok(tcp) => break (udp, tcp),
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::AddrInUse, "{e}"),
        }
    };
    let at = udp.local_addr().unwrap();
    let asked = Rc::new(Cell::new(0));
    let (count, over_tcp) = (asked.clone(), replies.clone());
    tokio::task::spawn_local(async move {
        let mut b = [0; 1500];
        while let Ok((n, from)) = udp.recv_from(&mut b).await {
            count.set(count.get() + 1);
            if let Some(r) = reply(&replies, &b[..n], "udp") {
                udp.send_to(&r, from).await.unwrap();
            }
        }
    });
    tokio::task::spawn_local(async move {
        while let Ok((mut s, _)) = tcp.accept().await {
            let len = s.read_u16().await.unwrap() as usize;
            let mut q = vec![0; len];
            s.read_exact(&mut q).await.unwrap();
            let r = reply(&over_tcp, &q, "tcp").unwrap();
            s.write_all(&[&(r.len() as u16).to_be_bytes()[..], &r].concat()).await.unwrap();
        }
    });
    (at.to_string(), asked)
}
fn result<T: serde::Serialize>(r: rt_core::Result<T>) -> Value {
    match r {
        Ok(v) => json!({ "ok": v }),
        Err(e) => json!({ "error": shown(&e) }),
    }
}
fn golden() -> Value {
    serde_json::from_str(include_str!("golden/dns.json")).unwrap()
}

#[test]
fn the_resolver_answers_as_nodes() {
    run_test(false, async {
        let g = golden();
        let (server, _) = serve(g["replies"].clone()).await;
        for r in g["results"].as_array().unwrap() {
            // Only the question nobody answers runs its time out.
            let timeout = if r[2]["error"]["code"] == "ETIMEOUT" { 200 } else { 60_000 };
            let resolver = Resolver::new(ResolverOptions { timeout: Some(timeout), tries: Some(1) });
            resolver.set_servers(&[&server]).unwrap();
            let host = r[1].as_str().unwrap();
            let got = match r[0].as_str().unwrap() {
                "resolve4" => result(resolver.resolve4(host).await),
                "resolve6" => result(resolver.resolve6(host).await),
                "resolveCname" => result(resolver.resolve_cname(host).await),
                "resolveNs" => result(resolver.resolve_ns(host).await),
                "resolvePtr" => result(resolver.resolve_ptr(host).await),
                "resolveTxt" => result(resolver.resolve_txt(host).await),
                "resolveMx" => result(resolver.resolve_mx(host).await),
                "resolveSrv" => result(resolver.resolve_srv(host).await),
                _ => result(resolver.reverse(host).await),
            };
            let mut want = r[2].clone();
            for record in want.get_mut("ok").and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut) {
                // The method called says it already.
                record.remove("type");
            }
            assert_eq!(got, want, "{} {host}", r[0]);
        }
    });
}

#[test]
fn servers_are_checked_and_shown() {
    for c in golden()["setServers"].as_array().unwrap() {
        let resolver = Resolver::new(ResolverOptions::default());
        let list: Vec<&str> = c[0].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect();
        assert_eq!(result(resolver.set_servers(&list).map(|()| resolver.get_servers())), c[1], "{list:?}");
    }
}

#[test]
fn cancel_ends_the_queries_in_flight() {
    run_test(false, async {
        let g = golden();
        let (server, asked) = serve(g["replies"].clone()).await;
        let resolver = Rc::new(Resolver::new(ResolverOptions::default()));
        resolver.set_servers(&[&server]).unwrap();
        let r = resolver.clone();
        let waiting = rt_core::spawn(async move { r.resolve4("silent.test").await });
        while asked.get() == 0 {
            rt_core::promise::tick().await;
        }
        resolver.cancel();
        assert_eq!(shown(&waiting.await.unwrap_err()), g["cancelled"]);
        // Later queries are not touched.
        assert_eq!(resolver.resolve4("big.test").await.unwrap(), ["7.7.7.7"]);
    });
}

#[test]
fn another_server_is_asked_when_one_refuses_or_is_gone() {
    run_test(false, async {
        let g = golden();
        let (server, asked) = serve(g["replies"].clone()).await;
        // Connected to itself, the socket keeps the port from others and refuses what they send.
        let closed = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        closed.connect(closed.local_addr().unwrap()).unwrap();
        let gone = closed.local_addr().unwrap().to_string();
        let resolver = Resolver::new(ResolverOptions { timeout: Some(60_000), tries: Some(1) });
        resolver.set_servers(&[&gone, &server]).unwrap();
        assert_eq!(resolver.resolve4("a.test").await.unwrap(), ["1.2.3.4", "5.6.7.8"]);
        resolver.set_servers(&[&gone]).unwrap();
        assert_eq!(resolver.resolve4("a.test").await.unwrap_err().message(), "queryA ECONNREFUSED a.test");
        resolver.set_servers(&[&server, &server]).unwrap();
        asked.set(0);
        assert_eq!(resolver.resolve4("fail.test").await.unwrap_err().code(), Some("ESERVFAIL"));
        assert_eq!(asked.get(), 2);
    });
}

#[test]
fn an_address_looks_itself_up() {
    run_test(false, async {
        for (host, want) in golden()["lookups"].as_object().unwrap() {
            assert_eq!(serde_json::to_value(lookup_all(host).await.unwrap()).unwrap(), *want, "{host:?}");
        }
        let local = lookup("localhost", LookupOptions { family: 4, ..Default::default() }).await.unwrap();
        assert_eq!((local.address.as_str(), local.family), ("127.0.0.1", 4));
        let e = lookup(&"x".repeat(300), LookupOptions::default()).await.unwrap_err();
        assert_eq!(e.prop("syscall"), Some(&json!("getaddrinfo")));
    });
}
