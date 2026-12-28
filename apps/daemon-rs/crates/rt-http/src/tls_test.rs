//! `tests/oracle/tls.mjs`: what is said of each certificate, over a real handshake.
use crate::client::{AgentChoice, RequestOptions, https_get};
use crate::tls::{self, TlsOptions};
use rt_core::Error;
use rt_core::runtime::run_test;
use rt_process::net;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Fresh certificates in a directory that goes with the guard; `None` without `openssl`.
struct Certs(String);
impl Certs {
    fn make(name: &str) -> Option<Self> {
        let dir = std::env::temp_dir().join(format!("rt-tls-{}-{name}", std::process::id()));
        let dir = dir.to_str().unwrap().to_string();
        std::process::Command::new("openssl").arg("version").output().ok()?;
        let made = std::process::Command::new("bash").arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle/certs.sh")).arg(&dir).status();
        assert!(made.unwrap().success());
        Some(Self(dir))
    }
    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(format!("{}/{file}", self.0)).unwrap()
    }
}
impl Drop for Certs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
/// A TLS server that tells every client the name it asked for, once it said something.
async fn serve(chain: String, key: String) -> u16 {
    let chain: Vec<_> = CertificateDer::pem_slice_iter(chain.as_bytes()).map(Result::unwrap).collect();
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap();
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    // By a resolver: `with_single_cert` refuses the certificates only OpenSSL can read.
    let signer = provider.key_provider.load_private_key(key).unwrap();
    let certified = rustls::sign::SingleCertAndKey::from(rustls::sign::CertifiedKey::new(chain, signer));
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(certified));
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::task::spawn_local(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let Ok(mut s) = acceptor.accept(socket).await else { continue };
            let name = s.get_ref().1.server_name().unwrap_or("false").to_string();
            let mut some = [0; 4096];
            let _ = s.read(&mut some).await;
            let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nsni={name}").as_bytes()).await;
            let _ = s.shutdown().await;
        }
    });
    port
}
fn told(e: &Error) -> Value {
    json!([e.name(), e.code(), e.message(), e.prop("reason"), e.prop("host")])
}

#[test]
fn certificates_are_judged_as_in_node() {
    let Some(certs) = Certs::make("judged") else { return println!("no openssl here") };
    let golden: Vec<(String, String, Option<String>, String, Value)> = serde_json::from_str(include_str!("../tests/golden/tls.json")).unwrap();
    run_test(false, async {
        for (chain, key, ca, name, want) in golden {
            // Homebrew's openssl, newer than the one these were recorded with, names the issuer's key in this one too.
            if cfg!(target_os = "macos") && chain == "cnonly" && ca.as_deref() == Some("forged") {
                continue;
            }
            let port = serve(certs.read(&format!("{chain}.pem")), certs.read(&format!("{key}.key"))).await;
            let tls = TlsOptions {
                ca: ca.iter().map(|ca| certs.read(&format!("{ca}.pem"))).collect(),
                servername: (name != "127.0.0.1").then(|| name.clone()),
                ..Default::default()
            };
            let at = RequestOptions { host: Some("127.0.0.1".into()), port: Some(port), agent: AgentChoice::New, tls: Some(tls), ..Default::default() };
            let got = match https_get(at).unwrap().response().await {
                Ok(res) => json!(res.collect_text().await.unwrap()),
                Err(e) => told(&e),
            };
            // rustls sends the name in lower case.
            let want = want.as_str().map_or(want.clone(), |t| json!(t.to_lowercase()));
            assert_eq!(got, want, "{chain} {ca:?} {name}");
        }
    });
}

#[test]
fn what_is_no_tls_is_refused() {
    run_test(false, async {
        let plain = net::create_server(net::ServerOptions::default(), |c| {
            c.on_error(|_| {});
            let k = c.clone();
            c.once_data_fn(move |_| k.end_with("HTTP/1.1 400 Bad Request\r\n\r\n"));
        });
        plain.listen((0, "127.0.0.1")).await.unwrap();
        // What it was sent is read first, or the end would be a reset.
        let gone = net::create_server(net::ServerOptions::default(), |c| {
            let k = c.clone();
            c.once_data_fn(move |_| k.destroy());
        });
        gone.listen((0, "127.0.0.1")).await.unwrap();
        let ask = async |port: u16| {
            let at = RequestOptions { host: Some("127.0.0.1".into()), port: Some(port), agent: AgentChoice::New, ..Default::default() };
            https_get(at).unwrap().response().await.unwrap_err()
        };
        let e = ask(plain.port()).await;
        assert_eq!((e.code(), e.prop("reason")), (Some("ERR_SSL_WRONG_VERSION_NUMBER"), Some(&json!("wrong version number"))));
        let e = ask(gone.port()).await;
        assert_eq!(e.code(), Some("ECONNRESET"));
        assert_eq!(e.message(), "Client network socket disconnected before secure TLS connection was established");
        assert_eq!((e.prop("host"), e.prop("port")), (Some(&json!("127.0.0.1")), Some(&json!(gone.port()))));
    });
}

#[test]
fn a_certificate_can_be_let_through() {
    let Some(certs) = Certs::make("through") else { return println!("no openssl here") };
    run_test(false, async {
        let port = serve(certs.read("selfs.pem"), certs.read("selfs.key")).await;
        let s = tls::connect((port, "127.0.0.1"), TlsOptions { no_reject_unauthorized: true, servername: Some("localhost".into()), ..Default::default() });
        s.write("early");
        assert_eq!(s.collect_text().await.unwrap(), "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nsni=localhost");
        assert!(!s.authorized());
        assert_eq!(s.authorization_error().unwrap().code(), Some("DEPTH_ZERO_SELF_SIGNED_CERT"));
    });
}
