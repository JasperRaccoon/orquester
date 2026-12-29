//! `buildConnector` (`lib/core/connect.js`).
use super::errors;
use crate::socket::Socket;
use crate::tls::{self, TlsOptions};
use rt_core::time::set_timeout;
use rt_core::{Result, next_tick};
use rt_fs::stream::{Duplex, WeakStream};
use rt_process::dns::LookupFunction;
use rt_process::net::{self, ConnectOptions};
use std::cell::RefCell;
use std::rc::Rc;

/// Where a connector is asked to connect.
#[derive(Clone, Debug, Default)]
pub struct ConnectTarget {
    /// The name or address, an IPv6 one without brackets.
    pub hostname: String,
    /// `hostname[:port]`.
    pub host: String,
    /// `https:` or `http:`.
    pub protocol: String,
    /// Empty for the protocol's own.
    pub port: String,
    pub servername: Option<String>,
}
/// Gets the open connection, or why there is none.
pub type ConnectCallback = Box<dyn FnOnce(Result<Socket>)>;
/// What opens a client's connections (`connect(options, callback)`).
pub type Connector = Rc<dyn Fn(ConnectTarget, ConnectCallback)>;

/// The options of `buildConnector`, and of `new Agent({ connect })`.
#[derive(Clone, Default)]
pub struct ConnectorOptions {
    /// Milliseconds; 10000 by default, 0 for ever.
    pub timeout: Option<i64>,
    /// Resolves the host instead of `dns.lookup`: how a caller pins vetted addresses.
    pub lookup: Option<LookupFunction>,
    /// `ca`, `cert`, `key`, `rejectUnauthorized`, `servername`.
    pub tls: TlsOptions,
}

/// `buildConnector(options)`: plain TCP or TLS by the target's protocol, given up after the timeout.
pub fn build_connector(options: ConnectorOptions) -> Connector {
    Rc::new(move |to, callback| {
        let secure = to.protocol == "https:";
        let port = to.port.parse().unwrap_or(if secure { 443 } else { 80 });
        let at = ConnectOptions {
            port,
            host: Some(to.hostname.clone()),
            lookup: options.lookup.clone(),
            no_delay: true,
            keep_alive: true,
            keep_alive_initial_delay: 60_000,
            high_water_mark: Some(if secure { 16 * 1024 } else { 64 * 1024 }),
            ..Default::default()
        };
        let socket: Socket = if secure {
            let servername = to.servername.clone().or_else(|| options.tls.servername.clone()).or_else(|| super::request::server_name(Some(&to.host)));
            tls::connect(at, TlsOptions { servername, alpn_protocols: vec!["http/1.1".into()], ..options.tls.clone() }).into()
        } else {
            net::connect(at).into()
        };
        let clear = connect_timeout(&socket, options.timeout.unwrap_or(10_000), &to.hostname, port);
        let callback = Rc::new(RefCell::new(Some(callback)));
        let (cb, stop) = (callback.clone(), clear.clone());
        // The wrapper has to live until then: the connection only knows its own stream.
        let keep = RefCell::new(Some(socket.clone()));
        let opened = move || {
            let stop = stop.clone();
            next_tick(move || stop());
            let (cb, kept) = (cb.borrow_mut().take(), keep.borrow_mut().take());
            if let (Some(cb), Some(s)) = (cb, kept) {
                cb(Ok(s));
            }
        };
        match socket.tls() {
            Some(s) => s.once_secure_connect(opened),
            None => socket.once_connect(opened),
        };
        socket.on_error(move |e| {
            let stop = clear.clone();
            next_tick(move || stop());
            let cb = callback.borrow_mut().take();
            if let Some(cb) = cb {
                cb(Err(e.clone()));
            }
        });
    })
}

/// `setupConnectTimeout`: answers what stops it.
fn connect_timeout(socket: &Socket, ms: i64, hostname: &str, port: u16) -> Rc<dyn Fn()> {
    if ms <= 0 {
        return Rc::new(|| {});
    }
    let (socket, text): (WeakStream<Duplex>, _) = (socket.as_duplex().downgrade(), format!("(attempted address: {hostname}:{port}, timeout: {ms}ms)"));
    let timer = set_timeout(ms, move || {
        if let Some(s) = socket.upgrade().filter(|s| !s.destroyed()) {
            s.destroy_with(errors::connect_timeout(format!("Connect Timeout Error {text}")));
        }
    });
    Rc::new(move || timer.clear())
}
