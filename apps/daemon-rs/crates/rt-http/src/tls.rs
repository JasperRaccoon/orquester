//! `node:tls`, the client side: certificates are judged as OpenSSL and `tls.checkServerIdentity` do, codes included.
use rt_core::events::{Emitter, Subscription};
use rt_core::{Error, Result};
use rt_fs::stream::{AnyStream, Bytes, Callback, Duplex, DuplexOptions, Stream, WeakStream};
use rt_process::net;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, SignatureVerificationAlgorithm, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore, SignatureScheme};
use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::ops::Deref;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

/// `tls.connect` options besides where to connect.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub struct TlsOptions {
    /// `ca`: PEM text to trust instead of the bundled roots (and `NODE_EXTRA_CA_CERTS`). Each may hold several.
    pub ca: Vec<String>,
    /// `cert`: a client certificate chain in PEM.
    pub cert: Option<String>,
    /// `key`: its private key in PEM.
    pub key: Option<String>,
    /// `servername`: the name asked for and checked. `None` is the host connected to; an address is never sent.
    pub servername: Option<String>,
    /// `rejectUnauthorized: false`.
    pub no_reject_unauthorized: bool,
    /// `ALPNProtocols`.
    pub alpn_protocols: Vec<String>,
}

enum Raw {
    Net(net::Socket),
    Plain(Duplex),
}
impl Raw {
    fn duplex(&self) -> &Duplex {
        match self {
            Raw::Net(s) => s.as_duplex(),
            Raw::Plain(d) => d,
        }
    }
    fn write(&self, chunk: Bytes, done: Callback) {
        match self {
            Raw::Net(s) => s.write_cb(chunk, |r| done.done(r)),
            Raw::Plain(d) => d.write_cb(chunk, |r| done.done(r)),
        };
    }
}

struct Inner {
    raw: Raw,
    conn: RefCell<Option<ClientConnection>>,
    duplex: RefCell<Option<WeakStream<Duplex>>>,
    host: Option<String>,
    port: Option<u16>,
    path: Option<String>,
    secure: Cell<bool>,
    ended: Cell<bool>,
    waiting: RefCell<Vec<(Bytes, Callback)>>,
    finishing: RefCell<Option<Callback>>,
    on_secure: Emitter<()>,
    verdict: Arc<Mutex<Option<Refusal>>>,
    listeners: RefCell<Vec<Subscription>>,
}

/// `tls.TLSSocket`: derefs to its [`Duplex`] of plain text.
#[derive(Clone)]
pub struct TlsSocket {
    duplex: Duplex,
    i: Rc<Inner>,
}
impl Deref for TlsSocket {
    type Target = Duplex;
    fn deref(&self) -> &Duplex {
        &self.duplex
    }
}
impl AnyStream for TlsSocket {
    fn stream(&self) -> Stream {
        self.duplex.stream()
    }
}
impl From<TlsSocket> for Duplex {
    fn from(s: TlsSocket) -> Self {
        s.duplex
    }
}
impl std::fmt::Debug for TlsSocket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TLSSocket")
    }
}

/// `tls.connect(options)`: the socket at once. `secureConnect` or `error` follows; what is written before waits.
pub fn connect(to: impl Into<net::ConnectOptions>, options: TlsOptions) -> TlsSocket {
    let mut to = to.into();
    to.allow_half_open = false;
    let host = to.host.clone().or_else(|| to.path.is_none().then(|| "localhost".to_string()));
    let (port, path) = (to.path.is_none().then_some(to.port), to.path.clone());
    TlsSocket::over(Raw::Net(net::connect(to)), host, port, path, options)
}

impl TlsSocket {
    /// `tls.connect({ socket, host })`: over an open connection of any kind.
    pub fn wrap(socket: impl Into<Duplex>, host: &str, options: TlsOptions) -> Self {
        Self::over(Raw::Plain(socket.into()), Some(host.into()), None, None, options)
    }
    fn over(raw: Raw, host: Option<String>, port: Option<u16>, path: Option<String>, options: TlsOptions) -> Self {
        let verdict = Arc::new(Mutex::new(None));
        let name = options.servername.clone().filter(|s| !s.is_empty()).or_else(|| host.clone()).unwrap_or_else(|| "localhost".into());
        let made = session(&options, &name, verdict.clone());
        let (conn, failed) = match made {
            Ok(c) => (Some(c), None),
            Err(e) => (None, Some(e)),
        };
        let i = Rc::new(Inner {
            raw,
            conn: RefCell::new(conn),
            duplex: RefCell::default(),
            host,
            port,
            path,
            secure: Cell::new(false),
            ended: Cell::new(false),
            waiting: RefCell::default(),
            finishing: RefCell::default(),
            on_secure: Emitter::new(),
            verdict,
            listeners: RefCell::default(),
        });
        let (r, w, f, d) = (i.clone(), i.clone(), i.clone(), i.clone());
        let mut o = DuplexOptions::new()
            .read(move |_, _| r.raw.duplex().resume())
            .write(move |_, chunk, done| w.write(chunk, done))
            .final_(move |_, done| f.finish(done))
            .destroy(move |_, error, done| d.close(error, done));
        o.no_half_open = true;
        let duplex = Duplex::new(o);
        duplex.close_with_handle();
        *i.duplex.borrow_mut() = Some(duplex.downgrade());
        let this = Self { duplex, i };
        if let Some(e) = failed {
            this.duplex.destroy_with(e);
            return this;
        }
        let raw = this.i.raw.duplex();
        let (d, e, c, x) = (this.i.clone(), this.i.clone(), this.i.clone(), this.i.clone());
        let listeners = vec![
            raw.on_data(move |chunk| d.received(chunk)),
            raw.on_end(move || e.raw_ended()),
            raw.on_error(move |error| x.fail(error.clone())),
            raw.on_close(move || {
                // After its end it closes by itself, once what was read is read.
                if let Some(d) = c.stream().filter(|_| !c.ended.get()) {
                    d.destroy();
                }
            }),
        ];
        *this.i.listeners.borrow_mut() = listeners;
        this.i.send(None);
        this
    }
    /// The plain text side as a `Duplex`.
    pub fn as_duplex(&self) -> &Duplex {
        &self.duplex
    }
    /// The TCP or unix socket under it.
    pub fn net(&self) -> Option<&net::Socket> {
        if let Raw::Net(s) = &self.i.raw { Some(s) } else { None }
    }
    /// `on("secureConnect", f)`: the handshake is over and the certificate good.
    pub fn on_secure_connect(&self, f: impl Fn() + 'static) -> Subscription {
        self.i.on_secure.on(move |()| f())
    }
    /// `once("secureConnect", f)`.
    pub fn once_secure_connect(&self, f: impl Fn() + 'static) -> Subscription {
        self.i.on_secure.once(move |()| f())
    }
    /// Whether `secureConnect` came.
    pub fn secure(&self) -> bool {
        self.i.secure.get()
    }
    /// `socket.authorized`.
    pub fn authorized(&self) -> bool {
        self.secure() && self.authorization_error().is_none()
    }
    /// `socket.authorizationError`: why the certificate was refused, also with `no_reject_unauthorized`.
    pub fn authorization_error(&self) -> Option<Error> {
        self.i.refusal()
    }
    /// `socket.alpnProtocol`.
    pub fn alpn_protocol(&self) -> Option<String> {
        self.i.conn.borrow().as_ref()?.alpn_protocol().map(|p| String::from_utf8_lossy(p).into_owned())
    }
    /// `destroySoon()`.
    pub fn destroy_soon(&self) {
        if self.duplex.writable() {
            self.duplex.end();
        }
        if self.duplex.writable_finished() {
            self.duplex.destroy();
        } else {
            let d = self.duplex.downgrade();
            self.duplex.once_finish(move || {
                if let Some(d) = d.upgrade() {
                    d.destroy();
                }
            });
        }
    }
}

impl Inner {
    fn stream(&self) -> Option<Duplex> {
        self.duplex.borrow().as_ref()?.upgrade()
    }
    fn refusal(&self) -> Option<Error> {
        self.verdict.lock().ok()?.as_ref().map(Refusal::error)
    }
    fn fail(&self, error: Error) {
        if let Some(d) = self.stream() {
            d.destroy_with(error);
        }
    }
    /// Hands the connection what TLS has for it; `done` goes with the last of it.
    fn send(&self, done: Option<Callback>) {
        let mut out = vec![];
        if let Some(c) = &mut *self.conn.borrow_mut() {
            while c.wants_write() && c.write_tls(&mut out).is_ok() {}
        }
        match done {
            _ if out.is_empty() => {
                if let Some(cb) = done {
                    cb.ok();
                }
            }
            Some(cb) => self.raw.write(out.into(), cb),
            None => self.raw.write(out.into(), Callback::new(|_| {})),
        }
    }
    fn write(&self, chunk: Bytes, done: Callback) {
        if !self.secure.get() {
            self.waiting.borrow_mut().push((chunk, done));
            return;
        }
        let failed = self.conn.borrow_mut().as_mut().and_then(|c| c.writer().write_all(&chunk).err());
        match failed {
            Some(e) => done.err(Error::new(e.to_string())),
            None => self.send(Some(done)),
        }
    }
    fn finish(&self, done: Callback) {
        if !self.secure.get() && !self.ended.get() {
            *self.finishing.borrow_mut() = Some(done);
            return;
        }
        if let Some(c) = &mut *self.conn.borrow_mut() {
            c.send_close_notify();
        }
        self.send(None);
        self.raw.duplex().end_cb(move |_| done.ok());
    }
    fn close(&self, error: Option<Error>, done: Callback) {
        self.listeners.take().iter().for_each(Subscription::off);
        self.raw.duplex().destroy();
        for (_, cb) in std::mem::take(&mut *self.waiting.borrow_mut()) {
            cb.err(Error::node("Error", "ERR_SOCKET_CLOSED_BEFORE_CONNECTION", "Socket closed before the connection was established"));
        }
        if let Some(cb) = self.finishing.take() {
            cb.ok();
        }
        self.on_secure.remove_all();
        done.call(error);
    }
    fn received(&self, chunk: &Bytes) {
        let mut rest = &chunk[..];
        while !rest.is_empty() {
            let Some(stream) = self.stream().filter(|s| !s.destroyed()) else { return };
            let mut plain = vec![];
            let mut over = false;
            let failed = {
                let mut conn = self.conn.borrow_mut();
                let Some(c) = conn.as_mut() else { return };
                match c.read_tls(&mut rest) {
                    Err(e) => Some(Error::new(e.to_string())),
                    Ok(_) => match c.process_new_packets() {
                        Err(e) => Some(tls_error(&e)),
                        Ok(state) => {
                            over = state.peer_has_closed();
                            plain.resize(state.plaintext_bytes_to_read(), 0);
                            c.reader().read_exact(&mut plain).err().map(|e| Error::new(e.to_string()))
                        }
                    },
                }
            };
            self.send(None);
            if let Some(e) = failed {
                stream.destroy_with(self.refusal().unwrap_or(e));
                return;
            }
            if !self.secure.get() && self.conn.borrow().as_ref().is_some_and(|c| !c.is_handshaking()) {
                self.secure.set(true);
                self.on_secure.emit(&());
                for (chunk, cb) in std::mem::take(&mut *self.waiting.borrow_mut()) {
                    self.write(chunk, cb);
                }
                if let Some(cb) = self.finishing.take() {
                    self.finish(cb);
                }
            }
            if !plain.is_empty() && !stream.push(plain) {
                self.raw.duplex().pause();
            }
            if over {
                self.eof(&stream);
                return;
            }
        }
    }
    fn eof(&self, stream: &Duplex) {
        if !self.ended.replace(true) {
            stream.push_eof();
            stream.read_n(0);
        }
    }
    fn raw_ended(&self) {
        let Some(stream) = self.stream() else { return };
        if self.secure.get() {
            return self.eof(&stream);
        }
        // `onConnectEnd`.
        self.ended.set(true);
        let mut e = Error::new("Client network socket disconnected before secure TLS connection was established").with_code("ECONNRESET");
        if let Some(p) = &self.path {
            e = e.with_prop("path", p.clone());
        }
        if let Some(h) = &self.host {
            e = e.with_prop("host", h.clone());
        }
        if let Some(p) = self.port {
            e = e.with_prop("port", p);
        }
        stream.destroy_with(e);
    }
}

fn tls_error(e: &rustls::Error) -> Error {
    use rustls::InvalidMessage;
    let ssl = |reason: &str| {
        let code = format!("ERR_SSL_{}", reason.to_uppercase().replace([' ', '/'], "_"));
        Error::new(format!("error:SSL routines::{reason}")).with_prop("library", "SSL routines").with_prop("reason", reason).with_code(code)
    };
    match e {
        rustls::Error::InvalidMessage(InvalidMessage::InvalidContentType | InvalidMessage::UnknownProtocolVersion) => ssl("wrong version number"),
        rustls::Error::AlertReceived(alert) => {
            let name = format!("{alert:?}");
            let mut words = String::from("tlsv1 alert");
            for c in name.chars() {
                if c.is_ascii_uppercase() {
                    words.push(' ');
                }
                words.push(c.to_ascii_lowercase());
            }
            ssl(&words)
        }
        other => ssl(&other.to_string()),
    }
}

// --- certificates --------------------------------------------------------------------------------
/// Why a certificate was refused.
#[derive(Clone, Debug)]
enum Refusal {
    /// What OpenSSL's chain check says.
    Chain(&'static str, &'static str),
    /// What `checkServerIdentity` says: the reason and the host.
    Name(String, String),
}
impl Refusal {
    fn error(&self) -> Error {
        match self {
            Refusal::Chain(code, text) => {
                let hint = if matches!(*code, "UNABLE_TO_GET_ISSUER_CERT" | "UNABLE_TO_VERIFY_LEAF_SIGNATURE" | "DEPTH_ZERO_SELF_SIGNED_CERT") {
                    "; if the root CA is installed locally, try running Node.js with --use-system-ca"
                } else {
                    ""
                };
                Error::new(format!("{text}{hint}")).with_code(*code)
            }
            Refusal::Name(reason, host) => {
                let text = format!("Hostname/IP does not match certificate's altnames: {reason}");
                Error::new(text).with_code("ERR_TLS_CERT_ALTNAME_INVALID").with_prop("reason", reason.clone()).with_prop("host", host.clone())
            }
        }
    }
}

/// What is trusted.
#[derive(Debug)]
struct Trust {
    store: RootCertStore,
    /// How many of them came without their certificate: the bundled ones.
    bundled: usize,
    /// The ones given in PEM.
    certs: Vec<CertificateDer<'static>>,
}
impl Trust {
    fn add_pem(&mut self, pem: &str) -> bool {
        let mut any = false;
        for der in CertificateDer::pem_slice_iter(pem.as_bytes()).flatten() {
            // One that webpki cannot use as an anchor still counts when it is the server's own.
            let _ = self.store.add(der.clone());
            self.certs.push(der);
            any = true;
        }
        any
    }
}
fn bundled() -> Arc<Trust> {
    static ROOTS: OnceLock<Arc<Trust>> = OnceLock::new();
    ROOTS
        .get_or_init(|| {
            let mut t = Trust { store: RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() }, bundled: webpki_roots::TLS_SERVER_ROOTS.len(), certs: vec![] };
            if let Some(pem) = std::env::var_os("NODE_EXTRA_CA_CERTS").and_then(|p| std::fs::read(p).ok()) {
                t.add_pem(&String::from_utf8_lossy(&pem));
            }
            Arc::new(t)
        })
        .clone()
}

fn session(options: &TlsOptions, name: &str, verdict: Arc<Mutex<Option<Refusal>>>) -> Result<ClientConnection> {
    // The note is about post-quantum key exchange, which a server may not insist on.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let trust = if options.ca.is_empty() {
        bundled()
    } else {
        let mut t = Trust { store: RootCertStore::empty(), bundled: 0, certs: vec![] };
        for pem in &options.ca {
            if !t.add_pem(pem) && !pem.trim().is_empty() {
                return Err(Error::node("Error", "ERR_OSSL_PEM_NO_START_LINE", "error:0480006C:PEM routines::no start line"));
            }
        }
        Arc::new(t)
    };
    let as_error = |e: rustls::Error| tls_error(&e);
    let verifier = Arc::new(Verifier { trust, name: name.into(), reject: !options.no_reject_unauthorized, provider: provider.clone(), verdict });
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(as_error)?
        .dangerous()
        .with_custom_certificate_verifier(verifier);
    let mut config = match (&options.cert, &options.key) {
        (Some(cert), Some(key)) => {
            let chain: Vec<_> = CertificateDer::pem_slice_iter(cert.as_bytes()).flatten().collect();
            let key = PrivateKeyDer::from_pem_slice(key.as_bytes())
                .map_err(|_| Error::node("Error", "ERR_OSSL_PEM_NO_START_LINE", "error:0480006C:PEM routines::no start line"))?;
            builder.with_client_auth_cert(chain, key).map_err(as_error)?
        }
        _ => builder.with_no_client_auth(),
    };
    config.alpn_protocols = options.alpn_protocols.iter().map(|p| p.as_bytes().to_vec()).collect();
    let bare = name.trim_end_matches('.');
    let sni = ServerName::try_from(bare.to_string()).ok();
    config.enable_sni = sni.is_some() && options.servername.as_deref() != Some("");
    let sni = sni.unwrap_or_else(|| ServerName::IpAddress(std::net::IpAddr::from([0, 0, 0, 0]).into()));
    let mut conn = ClientConnection::new(Arc::new(config), sni).map_err(as_error)?;
    conn.set_buffer_limit(None);
    Ok(conn)
}

#[derive(Debug)]
struct Verifier {
    trust: Arc<Trust>,
    name: String,
    reject: bool,
    provider: Arc<CryptoProvider>,
    verdict: Arc<Mutex<Option<Refusal>>>,
}
impl Verifier {
    fn judge(&self, leaf: &CertificateDer<'_>, sent: &[CertificateDer<'_>], now: UnixTime) -> std::result::Result<(), Refusal> {
        let bad = Refusal::Chain("CERT_REJECTED", "certificate rejected");
        let own = Cert::parse(leaf).ok_or(bad.clone())?;
        let sent_parsed: Vec<Cert> = sent.iter().filter_map(|c| Cert::parse(c)).collect();
        let trusted: Vec<Cert> = self.trust.certs.iter().filter_map(|c| Cert::parse(c)).collect();
        // The chain as OpenSSL builds it: trusted issuers first, then the ones the server sent.
        let mut chain = vec![own];
        let mut trusted_from = None;
        let is_trusted = |c: &Cert| trusted.iter().any(|t| t.der == c.der);
        let mut refusal = None;
        loop {
            let last = chain[chain.len() - 1];
            if is_trusted(&last) && trusted_from.is_none() {
                trusted_from = Some(chain.len() - 1);
            }
            if last.subject == last.issuer {
                if trusted_from.is_none() {
                    refusal = Some(if chain.len() == 1 {
                        Refusal::Chain("DEPTH_ZERO_SELF_SIGNED_CERT", "self-signed certificate")
                    } else {
                        Refusal::Chain("SELF_SIGNED_CERT_IN_CHAIN", "self-signed certificate in certificate chain")
                    });
                }
                break;
            }
            if let Some(t) = trusted.iter().find(|t| last.issued_by(t)) {
                trusted_from.get_or_insert(chain.len());
                chain.push(*t);
            } else if self.trust.store.roots.iter().take(self.trust.bundled).any(|r| r.subject.as_ref() == last.issuer) {
                trusted_from.get_or_insert(chain.len());
                break;
            } else if let Some(c) = sent_parsed.iter().find(|c| last.issued_by(c) && trusted_from.is_none() && !chain.iter().any(|h| h.der == c.der)) {
                chain.push(*c);
            } else {
                refusal = Some(if trusted_from.is_some() {
                    Refusal::Chain("UNABLE_TO_GET_ISSUER_CERT", "unable to get issuer certificate")
                } else if chain.len() == 1 {
                    Refusal::Chain("UNABLE_TO_VERIFY_LEAF_SIGNATURE", "unable to verify the first certificate")
                } else {
                    Refusal::Chain("UNABLE_TO_GET_ISSUER_CERT_LOCALLY", "unable to get local issuer certificate")
                });
                break;
            }
            if chain.len() > 100 {
                return Err(Refusal::Chain("CERT_CHAIN_TOO_LONG", "certificate chain too long"));
            }
        }
        // The dates are looked at whatever went wrong before, the server's own last: the last word counts.
        for c in chain.iter().rev() {
            if (now.as_secs() as i64) < c.not_before {
                refusal = Some(Refusal::Chain("CERT_NOT_YET_VALID", "certificate is not yet valid"));
            } else if now.as_secs() as i64 > c.not_after {
                refusal = Some(Refusal::Chain("CERT_HAS_EXPIRED", "certificate has expired"));
            }
        }
        if let Some(r) = refusal {
            return Err(r);
        }
        if trusted_from != Some(0) {
            let algorithms = self.provider.signature_verification_algorithms.all;
            let Ok(parsed) = rustls::server::ParsedCertificate::try_from(leaf) else {
                // webpki reads no version 1 certificate, which is what `openssl x509 -req` makes unless told
                // otherwise. OpenSSL takes one; here its issuer has to be a trusted one.
                let anchors = self.trust.store.roots.iter().filter(|r| r.subject.as_ref() == own.issuer);
                let mut keys = anchors.map(|r| r.subject_public_key_info.as_ref());
                if trusted_from != Some(1) || !own.version1 {
                    return Err(bad);
                }
                if !keys.any(|key| own.signed_by(key, algorithms)) {
                    return Err(Refusal::Chain("CERT_SIGNATURE_FAILURE", "certificate signature failure"));
                }
                return self.identity(&own);
            };
            rustls::client::verify_server_cert_signed_by_trust_anchor(&parsed, &self.trust.store, sent, now, algorithms).map_err(|e| {
                use rustls::CertificateError as C;
                match e {
                    rustls::Error::InvalidCertificate(C::BadSignature | C::UnknownIssuer) => {
                        Refusal::Chain("CERT_SIGNATURE_FAILURE", "certificate signature failure")
                    }
                    rustls::Error::InvalidCertificate(C::InvalidPurpose | C::InvalidPurposeContext { .. }) => {
                        Refusal::Chain("INVALID_PURPOSE", "unsuitable certificate purpose")
                    }
                    _ => Refusal::Chain("CERT_REJECTED", "certificate rejected"),
                }
            })?;
        }
        self.identity(&own)
    }
    fn identity(&self, own: &Cert) -> std::result::Result<(), Refusal> {
        check_server_identity(&self.name, own).map_err(|reason| Refusal::Name(reason, self.name.trim_end_matches('.').into()))
    }
}
impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        sent: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if let Err(why) = self.judge(leaf, sent, now) {
            if let Ok(mut v) = self.verdict.lock() {
                *v = Some(why);
            }
            if self.reject {
                return Err(rustls::CertificateError::ApplicationVerificationFailure.into());
            }
        }
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let known = &self.provider.signature_verification_algorithms;
        if let Some(own) = Cert::parse(cert).filter(|c| c.version1) {
            let algorithms = known.mapping.iter().find(|m| m.0 == dss.scheme).map_or(&[][..], |m| m.1);
            let good = algorithms.iter().any(|a| verifies(*a, own.key_info(), message, dss.signature()));
            return if good { Ok(HandshakeSignatureValid::assertion()) } else { Err(rustls::CertificateError::BadSignature.into()) };
        }
        rustls::crypto::verify_tls12_signature(message, cert, dss, known)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let known = &self.provider.signature_verification_algorithms;
        match Cert::parse(cert).filter(|c| c.version1) {
            Some(own) => rustls::crypto::verify_tls13_signature_with_raw_key(message, &own.key.into(), dss, known),
            None => rustls::crypto::verify_tls13_signature(message, cert, dss, known),
        }
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

/// The parts of an X.509 certificate the checks read. Names are DER without the outer sequence.
#[derive(Clone, Copy)]
struct Cert<'a> {
    der: &'a [u8],
    issuer: &'a [u8],
    subject: &'a [u8],
    not_before: i64,
    not_after: i64,
    extensions: Option<&'a [u8]>,
    version1: bool,
    /// The SubjectPublicKeyInfo, whole.
    key: &'a [u8],
    /// The part that is signed, whole; the algorithm it is signed with; and the signature.
    signed: &'a [u8],
    algorithm: &'a [u8],
    signature: &'a [u8],
}
/// Whether `signature` over `message` is of the key in the SubjectPublicKeyInfo with that content.
fn verifies(algorithm: &dyn SignatureVerificationAlgorithm, mut key_info: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let (Some((_, kind)), Some((_, [0, key @ ..]))) = (der(&mut key_info), der(&mut key_info)) else { return false };
    algorithm.public_key_alg_id().as_ref() == kind && algorithm.verify_signature(key, message, signature).is_ok()
}
/// One DER value: its tag and content; `input` moves past it.
fn der<'a>(input: &mut &'a [u8]) -> Option<(u8, &'a [u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, mut rest) = rest.split_first()?;
    let len = if first < 0x80 {
        first as usize
    } else {
        let n = (first & 0x7f) as usize;
        let mut len = 0usize;
        for &b in rest.get(..n).filter(|_| (1..=4).contains(&n))? {
            len = len << 8 | b as usize;
        }
        rest = &rest[n..];
        len
    };
    let content = rest.get(..len)?;
    *input = &rest[len..];
    Some((tag, content))
}
fn der_time((tag, text): (u8, &[u8])) -> Option<i64> {
    let text = std::str::from_utf8(text).ok()?;
    let (year, rest) = match tag {
        0x17 => {
            let y: i64 = text.get(..2)?.parse().ok()?;
            (if y < 50 { 2000 + y } else { 1900 + y }, text.get(2..)?)
        }
        _ => (text.get(..4)?.parse().ok()?, text.get(4..)?),
    };
    let n = |at: usize| rest.get(at..at + 2).and_then(|t| t.parse::<i64>().ok());
    let (month, day, hour, minute, second) = (n(0)?, n(2)?, n(4)?, n(6)?, n(8).unwrap_or(0));
    // Days from the civil calendar.
    let y = if month <= 2 { year - 1 } else { year };
    let (era, m) = (y.div_euclid(400), (month + 9) % 12);
    let yoe = y - era * 400;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + (153 * m + 2) / 5 + day - 1 - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}
impl<'a> Cert<'a> {
    fn parse(cert: &'a [u8]) -> Option<Self> {
        let (_, mut outer) = der(&mut &cert[..])?;
        let whole = outer;
        let (_, mut tbs) = der(&mut outer)?;
        let signed = &whole[..whole.len() - outer.len()];
        let (_, algorithm) = der(&mut outer)?;
        let (_, [0, signature @ ..]) = der(&mut outer)? else { return None };
        let version1 = tbs.first() != Some(&0xa0);
        if !version1 {
            der(&mut tbs)?;
        }
        der(&mut tbs)?;
        der(&mut tbs)?;
        let (_, issuer) = der(&mut tbs)?;
        let (_, mut validity) = der(&mut tbs)?;
        let not_before = der_time(der(&mut validity)?)?;
        let not_after = der_time(der(&mut validity)?)?;
        let (_, subject) = der(&mut tbs)?;
        let whole = tbs;
        der(&mut tbs)?;
        let key = &whole[..whole.len() - tbs.len()];
        let mut extensions = None;
        while let Some((tag, content)) = der(&mut tbs) {
            if tag == 0xa3 {
                extensions = der(&mut &content[..]).map(|e| e.1);
            }
        }
        Some(Self { der: cert, issuer, subject, not_before, not_after, extensions, version1, key, signed, algorithm, signature })
    }
    /// The content of its SubjectPublicKeyInfo.
    fn key_info(&self) -> &'a [u8] {
        der(&mut &self.key[..]).map_or(&[], |k| k.1)
    }
    /// Whether the key with this SubjectPublicKeyInfo signed it.
    fn signed_by(&self, key_info: &[u8], algorithms: &[&dyn SignatureVerificationAlgorithm]) -> bool {
        let mut fitting = algorithms.iter().filter(|a| a.signature_alg_id().as_ref() == self.algorithm);
        fitting.any(|a| verifies(*a, key_info, self.signed, self.signature))
    }
    /// `subject.CN`.
    fn common_names(&self) -> Vec<String> {
        let (mut names, mut rest) = (vec![], self.subject);
        while let Some((_, mut set)) = der(&mut rest) {
            while let Some((_, mut pair)) = der(&mut set) {
                if let (Some((_, [0x55, 0x04, 0x03])), Some((_, value))) = (der(&mut pair), der(&mut pair)) {
                    names.push(String::from_utf8_lossy(value).into_owned());
                }
            }
        }
        names
    }
    /// The value of the extension 2.5.29.`id`.
    fn extension(&self, id: u8) -> Option<&'a [u8]> {
        let mut rest = self.extensions?;
        while let Some((_, mut ext)) = der(&mut rest) {
            if der(&mut ext).is_some_and(|(_, oid)| oid == [0x55, 0x1d, id]) {
                let mut value = der(&mut ext)?;
                if value.0 == 0x01 {
                    value = der(&mut ext)?;
                }
                return Some(value.1);
            }
        }
        None
    }
    /// `X509_check_issued`: by name, and by the key identifiers when both tell them.
    fn issued_by(&self, issuer: &Cert) -> bool {
        // authorityKeyIdentifier holds `[0] keyIdentifier`.
        let wanted = self.extension(0x23).and_then(|mut v| der(&mut v)).and_then(|(_, mut list)| der(&mut list)).filter(|id| id.0 == 0x80);
        let has = issuer.extension(0x0e).and_then(|mut v| der(&mut v));
        issuer.subject == self.issuer && wanted.zip(has).is_none_or(|(a, b)| a.1 == b.1)
    }
    /// `subjectAltName`: tag and content of each.
    fn alt_names(&self) -> Vec<(u8, &'a [u8])> {
        let mut names = vec![];
        if let Some((_, mut list)) = self.extension(0x11).and_then(|mut v| der(&mut v)) {
            while let Some(name) = der(&mut list) {
                names.push(name);
            }
        }
        names
    }
}

fn split_host(host: &str) -> Vec<String> {
    host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase().split('.').map(str::to_string).collect()
}
/// `check(hostParts, pattern)`.
fn matches(host: &[String], pattern: &str) -> bool {
    let parts = split_host(pattern);
    if pattern.is_empty()
        || host.len() != parts.len()
        || parts.iter().any(|p| p.is_empty() || p.chars().any(|c| !('\u{21}'..='\u{7f}').contains(&c)))
        || host[1..] != parts[1..]
    {
        return false;
    }
    let stars: Vec<&str> = parts[0].split('*').collect();
    if stars.len() == 1 || parts[0].contains("xn--") {
        return host[0] == parts[0];
    }
    stars.len() == 2
        && parts.len() > 2
        && stars[0].len() + stars[1].len() <= host[0].len()
        && host[0].starts_with(stars[0])
        && host[0].ends_with(stars[1])
}
/// `tls.checkServerIdentity(hostname, cert)`: the reason it does not match.
fn check_server_identity(hostname: &str, cert: &Cert) -> std::result::Result<(), String> {
    let hostname = hostname.strip_suffix('.').unwrap_or(hostname);
    let text = |b: &[u8]| b.iter().map(|&b| b as char).collect::<String>();
    let (mut dns, mut ips, mut all) = (vec![], vec![], vec![]);
    for (tag, value) in cert.alt_names() {
        let shown = match tag & 0x1f {
            2 => {
                dns.push(text(value));
                format!("DNS:{}", text(value))
            }
            7 => {
                let ip = match value {
                    [a, b, c, d] => std::net::IpAddr::from([*a, *b, *c, *d]).to_string(),
                    _ => <[u8; 16]>::try_from(value).map(|v| std::net::IpAddr::from(v).to_string()).unwrap_or_default(),
                };
                ips.push(ip.clone());
                format!("IP Address:{ip}")
            }
            1 => format!("email:{}", text(value)),
            6 => format!("URI:{}", text(value)),
            _ => "othername:<unsupported>".into(),
        };
        all.push(shown);
    }
    if let Ok(ip) = hostname.parse::<std::net::IpAddr>() {
        return if ips.contains(&ip.to_string()) { Ok(()) } else { Err(format!("IP: {hostname} is not in the cert's list: {}", ips.join(", "))) };
    }
    let ascii = rt_js::url::Url::parse(&format!("http://{hostname}/")).map(|u| u.hostname().to_string()).unwrap_or_default();
    if net::is_ip(&ascii) != 0 {
        return Err("Host is a non-canonical IP address".into());
    }
    let host = split_host(&ascii);
    if !dns.is_empty() {
        return if dns.iter().any(|p| matches(&host, p)) {
            Ok(())
        } else {
            Err(format!("Host: {hostname}. is not in the cert's altnames: {}", all.join(", ")))
        };
    }
    let cn = cert.common_names();
    if cn.is_empty() {
        Err("Cert does not contain a DNS name".into())
    } else if cn.iter().any(|p| matches(&host, p)) {
        Ok(())
    } else {
        Err(format!("Host: {hostname}. is not cert's CN: {}", cn.join(",")))
    }
}
