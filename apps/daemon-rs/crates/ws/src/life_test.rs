//! What the programs do not show: TLS, errors nobody listens to, and what is left once it is over.
use crate::{ClientOptions, ReadyState, ServerOptions, WebSocket, WebSocketServer};
use rt::http::RequestOptions;
use rt::tls::TlsOptions;
use rt::{Deferred, tick};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn server(options: ServerOptions) -> (WebSocketServer, String) {
    let wss = WebSocketServer::new(ServerOptions { port: Some(0), host: Some("127.0.0.1".into()), ..options }).unwrap();
    wss.listening().await.unwrap();
    let url = format!("ws://127.0.0.1:{}", wss.port());
    (wss, url)
}

#[test]
fn nothing_is_left_of_a_closed_socket() {
    rt::runtime::run_test(false, async {
        let (wss, url) = server(ServerOptions::default()).await;
        let served = Deferred::new();
        let s = served.clone();
        wss.on_connection(move |ws, _| {
            // What a handler captures must not keep the socket it is on.
            let me = ws.clone();
            ws.on_message(move |data, _| me.send(data).unwrap());
            s.resolve(ws.downgrade());
        });
        let ws = WebSocket::new(&url, ClientOptions::default()).unwrap();
        let me = ws.clone();
        ws.on_open(move || me.send("hi").unwrap());
        assert_eq!(ws.next_message().await.unwrap(), ("hi".into(), true));
        assert_eq!(wss.clients().len(), 1);
        let (mine, theirs) = (ws.downgrade(), served.promise().await);
        let closed = theirs.upgrade().unwrap().closed();
        ws.close_with(4000, "bye").unwrap();
        assert_eq!(ws.closed().await, (4000, "bye".into()));
        assert_eq!(closed.await, (4000, "bye".into()));
        drop(ws);
        wss.close().await.unwrap();
        // Its request and its socket finish closing after it. With a leak this never ends.
        while mine.upgrade().is_some() || theirs.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    });
}

#[test]
fn what_the_other_side_does_not_read_is_buffered() {
    rt::runtime::run_test(false, async {
        const SIZE: usize = 1 << 20;
        let (wss, url) = server(ServerOptions::default()).await;
        let (served, arrived, total) = (Deferred::new(), Deferred::new(), Rc::new(Cell::new(0)));
        let (s, a) = (served.clone(), arrived.clone());
        wss.on_connection(move |ws, _| {
            ws.pause();
            let (total, a) = (total.clone(), a.clone());
            ws.on_message(move |data, _| {
                assert_eq!(data.len(), SIZE);
                if total.replace(total.get() + 1) == 23 {
                    a.resolve(());
                }
            });
            s.resolve(ws.clone());
        });
        let ws = WebSocket::new(&url, ClientOptions::default()).unwrap();
        ws.opened().await.unwrap();
        let written = Rc::new(Cell::new(0));
        for _ in 0..24 {
            let w = written.clone();
            ws.send_cb(vec![7; SIZE], Default::default(), move |r| w.set(w.get() + usize::from(r.is_ok()))).unwrap();
        }
        rt::time::sleep(50).await;
        assert!(ws.buffered_amount() > 8 * SIZE, "{}", ws.buffered_amount());
        assert!(written.get() < 24);
        served.promise().await.resume();
        arrived.promise().await;
        assert_eq!((written.get(), ws.buffered_amount()), (24, 0));
        ws.terminate();
    });
}

/// A long message is compressed on another thread: what is sent meanwhile waits its turn, and counts as buffered.
#[test]
fn compressed_messages_keep_their_order() {
    rt::runtime::run_test(false, async {
        let (wss, url) = server(ServerOptions { per_message_deflate: true.into(), ..Default::default() }).await;
        let sizes = [300_000, 3, 5000, 0, 1, 100_000, 4096, 4097, 7];
        wss.on_connection(move |ws, _| {
            for (i, size) in sizes.into_iter().enumerate() {
                ws.send(i.to_string().repeat(size)).unwrap();
            }
            assert_eq!(ws.buffered_amount() - ws.socket().unwrap().writable_length(), sizes.iter().sum::<usize>());
        });
        let ws = WebSocket::new(&url, ClientOptions::default()).unwrap();
        let (got, all) = (Rc::new(RefCell::new(Vec::new())), Deferred::new());
        let (heard, done) = (got.clone(), all.clone());
        ws.on_message(move |data, _| {
            heard.borrow_mut().push(String::from_utf8(data.to_vec()).unwrap());
            if heard.borrow().len() == sizes.len() {
                done.resolve(());
            }
        });
        all.promise().await;
        assert_eq!(ws.extensions(), "permessage-deflate");
        let sent: Vec<String> = sizes.into_iter().enumerate().map(|(i, size)| i.to_string().repeat(size)).collect();
        assert!(*got.borrow() == sent);
        ws.terminate();
    });
}

#[test]
fn an_error_nobody_listens_to_is_uncaught() {
    rt::runtime::run_test(false, async {
        let seen: Rc<RefCell<Vec<String>>> = Rc::default();
        let (log, was_closed) = (seen.clone(), Rc::new(Cell::new(false)));
        let _uncaught = tick::on_uncaught(move |e| log.borrow_mut().push(e.message().into()));
        let (wss, url) = server(ServerOptions { verify_client: Some(Rc::new(|_, done| done.done(false))), ..Default::default() }).await;
        let ws = WebSocket::new(&url, ClientOptions::default()).unwrap();
        let c = was_closed.clone();
        ws.on_close(move |_, _| c.set(true));
        ws.closed().await;
        assert_eq!(*seen.borrow(), ["Unexpected server response: 401"]);
        assert!(was_closed.get());
        assert_eq!(ws.ready_state(), ReadyState::Closed);
        wss.close().await.unwrap();
        assert_eq!(wss.close().await.unwrap_err().message(), "The server is not running");
    });
}

/// A server that upgrades one connection after another and says `hi` on each.
async fn tls_server(dir: &str) -> u16 {
    let chain: Vec<_> = CertificateDer::pem_file_iter(format!("{dir}/good.pem")).unwrap().map(Result::unwrap).collect();
    let key = PrivateKeyDer::from_pem_file(format!("{dir}/good.key")).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::task::spawn_local(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let Ok(mut s) = acceptor.accept(socket).await else { continue };
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") && s.read_buf(&mut head).await.is_ok_and(|n| n > 0) {}
            let head = String::from_utf8(head).unwrap();
            assert!(head.contains("Host: localhost:"), "{head}");
            let key = head.split("Sec-WebSocket-Key: ").nth(1).unwrap().split('\r').next().unwrap();
            let accept = crate::websocket::accept_of(key);
            let answer = format!("HTTP/1.1 101 x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
            let mut bytes = answer.into_bytes();
            bytes.extend([0x81, 2, b'h', b'i']);
            s.write_all(&bytes).await.unwrap();
            let _ = s.read(&mut [0; 64]).await;
        }
    });
    port
}
#[test]
fn over_tls() {
    let dir = std::env::temp_dir().join(format!("ws-tls-{}", std::process::id())).to_str().unwrap().to_string();
    if std::process::Command::new("openssl").arg("version").output().is_err() {
        return println!("no openssl here");
    }
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../rt-http/tests/oracle/certs.sh");
    assert!(std::process::Command::new("bash").args([script, &dir]).status().unwrap().success());
    let ca = std::fs::read_to_string(format!("{dir}/root.pem")).unwrap();
    rt::runtime::run_test(false, async {
        let url = format!("wss://localhost:{}/", tls_server(&dir).await);
        let request = RequestOptions { tls: Some(TlsOptions { ca: vec![ca], ..Default::default() }), ..Default::default() };
        let ws = WebSocket::new(&url, ClientOptions { request, ..Default::default() }).unwrap();
        assert_eq!(ws.next_message().await.unwrap(), ("hi".into(), false));
        ws.terminate();
        let ws = WebSocket::new(&url, ClientOptions::default()).unwrap();
        assert_eq!(ws.opened().await.unwrap_err().code(), Some("UNABLE_TO_VERIFY_LEAF_SIGNATURE"));
    });
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Node 24 with ws 8.21: thirteen `close(callback)` of one server warn at the eleventh, once.
#[test]
fn closing_over_and_over_warns_of_the_listeners() {
    rt::runtime::run_test(false, async {
        let warnings = Rc::new(RefCell::new(Vec::new()));
        let heard = warnings.clone();
        let listening = rt::process::on_warning(move |warning| heard.borrow_mut().push(warning.to_string()));
        let close = |times: usize| async move {
            let wss = WebSocketServer::new(ServerOptions { no_server: true, ..Default::default() }).unwrap();
            let closed: Vec<_> = (0..times).map(|_| wss.close()).collect();
            for closed in closed {
                closed.await.unwrap();
            }
        };
        close(10).await;
        assert_eq!(*warnings.borrow(), Vec::<String>::new());
        close(13).await;
        listening.off();
        let warning = "MaxListenersExceededWarning: Possible EventEmitter memory leak detected. 11 close listeners added to [WebSocketServer]. \
                       MaxListeners is 10. Use emitter.setMaxListeners() to increase limit";
        assert_eq!(*warnings.borrow(), [warning]);
    });
}

#[test]
fn a_message_listener_that_panics_ends_its_connection() {
    rt::runtime::run_test(false, async {
        // Compressed, and in a turn of its own: both are told in a task of the receiver.
        for (compressed, at_once) in [(true, true), (false, false)] {
            let options = ServerOptions { per_message_deflate: compressed.into(), allow_synchronous_events: Some(at_once), ..Default::default() };
            let (wss, url) = server(options).await;
            wss.on_connection(|ws, _| _ = ws.on_message(|_, _| panic!("a listener")));
            let ws = WebSocket::new(&url, ClientOptions::default()).unwrap();
            let me = ws.clone();
            ws.on_open(move || me.send("x".repeat(4096)).unwrap());
            let closed = tokio::time::timeout(std::time::Duration::from_secs(60), ws.closed()).await;
            assert_eq!(closed.expect("closed").0, 1006);
        }
    });
}
