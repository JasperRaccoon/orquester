//! `tests/oracle/send.mjs`: what goes over the wire and what is made of the answer, against servers of its own here.
use rt::crypto::{self, EcdhP256};
use rt::http::{Agent, AgentOptions, HttpHeaders};
use rt::{base64, https};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use web_push_js::*;

fn receiver() -> EcdhP256 {
    EcdhP256::from_private_key(&[9; 32]).unwrap()
}
const AUTH: &str = "juarI8x__VnHvsOgfeAPHg";

/// What the servers are to do now, and what they saw.
#[derive(Default)]
struct Script {
    steps: RefCell<Vec<Value>>,
    through: RefCell<Vec<Value>>,
    /// The connection, the head and the body.
    seen: RefCell<Vec<(i64, String, Vec<u8>)>>,
    asked: RefCell<Vec<String>>,
    connections: Cell<i64>,
    /// `seen` or `asked` got one more.
    arrived: Notify,
}

/// One message with its body, or `None` at the end of the connection.
async fn message(s: &mut (impl AsyncRead + Unpin), had: &mut Vec<u8>) -> Option<(String, Vec<u8>)> {
    loop {
        if let Some(end) = had.windows(4).position(|w| w == b"\r\n\r\n").map(|e| e + 4) {
            let head: String = had[..end].iter().map(|b| char::from(*b)).collect();
            let size = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ")?.parse().ok()).unwrap_or(0);
            if had.len() >= end + size {
                let rest = had.split_off(end + size);
                return Some((head, std::mem::replace(had, rest).split_off(end)));
            }
        }
        if s.read_buf(had).await.ok()? == 0 {
            return None;
        }
    }
}
/// Plays a list; false when the connection is over.
async fn play(s: &mut (impl AsyncRead + AsyncWrite + Unpin), steps: &[Value]) -> bool {
    for step in steps {
        match step.as_str() {
            None => tokio::time::sleep(Duration::from_millis(step.as_u64().unwrap())).await,
            Some("KEEP") => return true,
            Some("RESET") => return false,
            Some("HOLD") => {
                while s.read(&mut [0; 64]).await.is_ok_and(|n| n > 0) {}
                return false;
            }
            Some("END") => break,
            Some(text) => {
                let bytes: Vec<u8> = text.chars().map(|c| c as u8).collect();
                let _ = s.write_all(&bytes).await;
                let _ = s.flush().await;
            }
        }
    }
    let _ = s.shutdown().await;
    while s.read(&mut [0; 64]).await.is_ok_and(|n| n > 0) {}
    false
}
async fn endpoint(script: Rc<Script>, mut s: impl AsyncRead + AsyncWrite + Unpin) {
    script.connections.set(script.connections.get() + 1);
    let (n, mut had) = (script.connections.get(), Vec::new());
    while let Some((head, body)) = message(&mut s, &mut had).await {
        script.seen.borrow_mut().push((n, head, body));
        script.arrived.notify_one();
        let steps = script.steps.borrow().clone();
        if !play(&mut s, &steps).await {
            return;
        }
    }
}
async fn proxy(script: Rc<Script>, mut s: impl AsyncRead + AsyncWrite + Unpin, port: u16) {
    let Some((head, _)) = message(&mut s, &mut Vec::new()).await else { return };
    script.asked.borrow_mut().push(head);
    script.arrived.notify_one();
    let steps = script.through.borrow().clone();
    if steps[0] != "TUNNEL" {
        play(&mut s, &steps).await;
        return;
    }
    let mut to = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
    let _ = tokio::io::copy_bidirectional(&mut s, &mut to).await;
}
fn acceptor(certs: &str) -> tokio_rustls::TlsAcceptor {
    let read = |f: &str| std::fs::read(format!("{certs}/{f}.pem")).unwrap();
    let chain = CertificateDer::pem_slice_iter(&read("cert")).map(Result::unwrap).collect();
    let key = PrivateKeyDer::from_pem_slice(&read("key")).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider);
    Arc::new(config.with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(chain, key).unwrap()).into()
}
async fn listen() -> (TcpListener, u16) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    (l, port)
}

/// The golden timeouts are of 100 ms and up: this many times longer, a loaded machine has its TLS handshake done and its request sent before.
const SLOWER: i64 = 5;

fn options(v: &Value) -> RequestOptions {
    let text = |v: &Value| v.as_str().map(Into::into);
    let mut o = RequestOptions::default();
    for (k, v) in v.as_object().unwrap() {
        match k.as_str() {
            "vapidDetails" => {
                let pair = EcdhP256::from_private_key(&[7; 32]).unwrap();
                o.vapid_details = Some(VapidDetails::new("mailto:orquester@example.com", base64::encode_url(pair.public_key()), base64::encode_url([7; 32])));
            }
            "contentEncoding" => o.content_encoding = Some(ContentEncoding::AesGcm),
            "urgency" => o.urgency = Some(v.as_str().unwrap().parse().unwrap()),
            "TTL" => o.ttl = v.as_f64(),
            "timeout" => o.timeout = v.as_i64().map(|ms| if ms > 0 { ms * SLOWER } else { ms }),
            "topic" => o.topic = text(v),
            "agent" => o.agent = Some(Agent::https(AgentOptions::default())),
            "proxy" if v.is_string() => o.proxy = Some(v.as_str().unwrap().into()),
            "proxy" => {
                let port = v["port"].as_str().and_then(|p| p.parse().ok());
                o.proxy = Some(ProxyOptions { host: text(&v["host"]), hostname: text(&v["hostname"]), port, username: text(&v["username"]), ..Default::default() }.into());
            }
            "headers" => {
                let h = o.headers.insert(HttpHeaders::new());
                v.as_object().unwrap().iter().for_each(|(k, v)| {
                    h.set(k, v.as_str().unwrap());
                });
            }
            _ => panic!("{k}"),
        }
    }
    o
}
/// `t=…`, `salt=…` and `dh=…` without what no two runs share.
fn same(mut text: String) -> String {
    for (name, with) in [("t=eyJ", "t=<jwt>"), ("salt=", "salt=<random>"), ("dh=", "dh=<random>")] {
        if let Some(at) = text.find(name) {
            let from = at + with.find('<').unwrap();
            let end = text[from..].find([',', '\r']).unwrap() + from;
            text.replace_range(at..end, with);
        }
    }
    text
}
/// RFC 8188 and 8291 read back: the only record of `body`.
fn opened(body: &[u8]) -> Vec<u8> {
    let (me, sender) = (receiver(), &body[21..86]);
    let ikm = [b"WebPush: info\0", &me.public_key()[..], sender].concat();
    let ikm = crypto::hkdf_sha256(&me.compute_secret(sender).unwrap(), &base64::decode(AUTH), &ikm, 32).unwrap();
    let of = |info: &str, n| crypto::hkdf_sha256(&ikm, &body[..16], format!("Content-Encoding: {info}\0").as_bytes(), n).unwrap();
    let (text, tag) = body[86..].split_last_chunk::<16>().unwrap();
    crypto::aes_gcm_decrypt(&of("aes128gcm", 16), &of("nonce", 12).try_into().unwrap(), &[], text, tag).unwrap()
}

/// `NODE_EXTRA_CA_CERTS` is read once a process, so the certificates come first and the test runs itself again with them.
#[test]
fn sends_as_the_package_does() {
    if let Ok(certs) = std::env::var("PUSH_CERTS") {
        return rt::runtime::run_test(false, all(certs));
    }
    let dir = rt::testing::temp_dir("web-push");
    let dir = dir.path();
    if std::process::Command::new("openssl").arg("version").output().is_err() {
        return println!("no openssl here");
    }
    let run = |c: &mut std::process::Command| assert!(c.status().unwrap().success());
    run(std::process::Command::new("bash").arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle/certs.sh")).arg(dir));
    let me = std::env::current_exe().unwrap();
    run(std::process::Command::new(me).args(["--exact", "sends_as_the_package_does", "--nocapture"]).env("PUSH_CERTS", dir).env("NODE_EXTRA_CA_CERTS", format!("{dir}/cert.pem")));
}
async fn all(certs: String) {
    let script = Rc::new(Script::default());
    let (server, port) = listen().await;
    let (plain, plain_port) = listen().await;
    let (secure, secure_port) = listen().await;
    let tls = acceptor(&certs);
    let (s, a) = (script.clone(), tls.clone());
    rt::spawn(async move {
        while let Ok((c, _)) = server.accept().await {
            let (s, a) = (s.clone(), a.clone());
            rt::spawn(async move {
                if let Ok(c) = a.accept(c).await {
                    endpoint(s, c).await;
                }
            })
            .detach();
        }
    })
    .detach();
    let s = script.clone();
    rt::spawn(async move {
        while let Ok((c, _)) = plain.accept().await {
            rt::spawn(proxy(s.clone(), c, port)).detach();
        }
    })
    .detach();
    let s = script.clone();
    rt::spawn(async move {
        while let Ok((c, _)) = secure.accept().await {
            if let Ok(c) = tls.accept(c).await {
                rt::spawn(proxy(s.clone(), c, port)).detach();
            }
        }
    })
    .detach();
    let ports = [("{PORT}", port), ("{PROXY}", plain_port), ("{SECURE}", secure_port)];
    let fill = |v: &Value| -> Value { serde_json::from_str(&ports.iter().fold(v.to_string(), |t, (k, p)| t.replace(k, &p.to_string()))).unwrap() };
    let hide = |t: String| same(ports.iter().fold(t, |t, (k, p)| t.replace(&p.to_string(), k)));

    let golden: Vec<Vec<Value>> = serde_json::from_str(include_str!("golden/send.json")).unwrap();
    let (mut rows, mut wrong) = (0, 0);
    for row in golden {
        let [what, endpoint, payload, asked, reply, via, answer, seen, proxied] = row.as_slice() else { panic!() };
        script.steps.replace(reply.as_array().unwrap().clone());
        script.through.replace(via.as_array().cloned().unwrap_or_default());
        script.seen.take();
        script.asked.take();
        let from = script.connections.get();
        let to = PushSubscription::new(fill(endpoint).as_str().unwrap(), base64::encode_url(receiver().public_key()), AUTH);
        let sent = send_notification(&to, payload.as_str(), options(&fill(asked)));
        // A row that stays pending gets, once the servers have all it sends, its own timeout and longer than any of their delays; the others only
        // have to answer.
        let pending = async {
            let limit = Duration::from_secs(10);
            if *answer != "pending" {
                return tokio::time::sleep(limit).await;
            }
            let sends = seen.as_array().unwrap().len() + proxied.as_array().unwrap().len();
            let all_sent = async {
                while script.seen.borrow().len() + script.asked.borrow().len() < sends {
                    script.arrived.notified().await;
                }
            };
            let _ = tokio::time::timeout(limit, all_sent).await;
            let own = asked["timeout"].as_i64().unwrap_or(0) * SLOWER;
            tokio::time::sleep(Duration::from_millis(own as u64 + 300)).await;
        };
        let sent = tokio::select! {
            sent = sent => Some(sent),
            () = pending => None,
        };
        let got = match sent {
            None => json!("pending"),
            Some(Ok(r)) => json!({ "ok": { "statusCode": r.status_code, "body": r.body, "headers": r.headers } }),
            Some(Err(e)) => {
                let push = e.downcast_ref::<WebPushError>().map(|p| {
                    assert_eq!(e.prop("statusCode"), Some(&json!(p.status_code)));
                    e.props().clone()
                });
                json!({ "error": [e.name(), e.message(), e.code(), push] })
            }
        };
        if !reply.as_array().unwrap().contains(&json!("KEEP")) {
            https::global_agent().destroy();
        }
        let got: Value = serde_json::from_str(&hide(got.to_string())).unwrap();
        for (_, head, body) in script.seen.borrow().iter().filter(|(_, h, _)| h.contains("aes128gcm")) {
            assert_eq!(opened(body), [payload.as_str().unwrap().as_bytes(), &[2]].concat(), "{head}");
        }
        let heads: Value = script.seen.borrow().iter().map(|(n, h, b)| json!([n - from, hide(h.clone()), b.len()])).collect();
        let via: Value = script.asked.borrow().iter().map(|h| hide(h.clone())).collect();
        rows += 1;
        for (part, got, want) in [("answer", &got, answer), ("requests", &heads, seen), ("proxy", &via, proxied)] {
            if got != want {
                wrong += 1;
                println!("{what}: {part}\n  got  {got}\n  want {want}");
            }
        }
    }
    println!("{rows} rows");
    assert_eq!(wrong, 0);
}

#[test]
fn keys_are_a_pair_and_never_the_same() {
    let (a, b) = (generate_vapid_keys(), generate_vapid_keys());
    assert_ne!(a, b);
    let pair = EcdhP256::from_private_key(&base64::decode(&a.private_key)).unwrap();
    assert_eq!(base64::encode_url(pair.public_key()), a.public_key);
    assert_eq!((a.private_key.len(), a.public_key.len()), (43, 87));
}
