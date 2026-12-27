//! A connection through a proxy: `https-proxy-agent` 7 (MIT, Copyright Nathan Rajlich).
use crate::{Proxy, ProxyOptions};
use rt::http::Socket;
use rt::net::{self, ConnectOptions, is_ip, is_ipv6};
use rt::stream::{Bytes, Duplex, DuplexOptions};
use rt::tls::{self, TlsOptions, TlsSocket};
use rt::uri::decode_uri_component;
use rt::url::Url;
use rt::{Deferred, Error, Result, base64};
use std::cell::RefCell;
use std::rc::Rc;

/// Where the proxy is and how to ask it: checked before anything is connected.
pub struct Tunnel {
    host: String,
    port: u16,
    secure: bool,
    username: Option<String>,
    password: Option<String>,
}
impl Tunnel {
    pub fn new(proxy: &Proxy) -> Result<Self> {
        let some = |t: Option<String>| t.filter(|t| !t.is_empty());
        let o = match proxy {
            Proxy::Options(o) => o.clone(),
            Proxy::Url(url) => {
                let url = Url::parse(url)?;
                ProxyOptions {
                    host: None,
                    hostname: Some(url.hostname().into()),
                    port: url.port().parse().ok(),
                    protocol: Some(url.protocol().into()),
                    username: Some(url.username().into()),
                    password: Some(url.password().into()),
                }
            }
        };
        let host = some(o.hostname).or(some(o.host)).unwrap_or_default();
        let host = host.strip_prefix('[').unwrap_or(&host);
        let host = host.strip_suffix(']').unwrap_or(host).to_string();
        let secure = o.protocol.as_deref() == Some("https:");
        Ok(Self { host, port: o.port.filter(|p| *p != 0).unwrap_or(if secure { 443 } else { 80 }), secure, username: o.username, password: o.password })
    }

    /// Asks the proxy for `host:port` and gives the connection to speak TLS over, or, when it refuses, one that has only
    /// its answer in it.
    pub async fn open(&self, host: &str, port: u16) -> Result<Way> {
        let to = ConnectOptions { host: Some(self.host.clone()), port: self.port, ..Default::default() };
        let socket: Socket = if self.secure { tls::connect(to, TlsOptions { alpn_protocols: vec!["http/1.1".into()], ..Default::default() }).into() } else { net::connect(to).into() };
        let at = if is_ipv6(host) { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
        let mut ask = format!("CONNECT {at} HTTP/1.1\r\n");
        let given = |t: &Option<String>| t.as_ref().is_some_and(|t| !t.is_empty());
        if given(&self.username) || given(&self.password) {
            let text = |t: &Option<String>| t.as_ref().map_or_else(|| Ok("undefined".into()), |t| decode_uri_component(t));
            let user = format!("{}:{}", text(&self.username)?, text(&self.password)?);
            ask.push_str(&format!("Proxy-Authorization: Basic {}\r\n", base64::encode(user)));
        }
        ask.push_str(&format!("Host: {at}\r\nProxy-Connection: close\r\n\r\n"));

        let answer = Deferred::<Result<Vec<u8>>>::new();
        let got = RefCell::new(Vec::new());
        let (data, end, error, closed) = (answer.clone(), answer.clone(), answer.clone(), answer.clone());
        let listeners = [
            socket.on_data(move |chunk| {
                let mut got = got.borrow_mut();
                got.extend_from_slice(chunk);
                if head_end(&got).is_some() {
                    data.resolve(Ok(got.clone()));
                }
            }),
            socket.on_end(move || {
                end.reject(ended());
            }),
            socket.on_error(move |e| {
                error.reject(e.clone());
            }),
            socket.on_close(move || {
                closed.reject(ended());
            }),
        ];
        socket.write(ask.as_str());
        let said = answer.promise().await;
        socket.pause();
        listeners.iter().for_each(|l| l.off());
        let said = said?;
        match status(&said) {
            Ok(200) => Ok(Way::Open(socket)),
            Ok(_) => {
                destroy(&socket);
                Ok(Way::Refused(said))
            }
            Err(e) => {
                destroy(&socket);
                Err(e)
            }
        }
    }
}

/// What [`Tunnel::open`] found.
pub enum Way {
    Open(Socket),
    /// The answer of the proxy, as far as it came with its headers.
    Refused(Vec<u8>),
}
impl Way {
    /// The connection the request goes on: TLS through the proxy, asking for `name`, or the refusal to read as if the
    /// endpoint gave it.
    pub fn into_socket(self, host: &str, name: &str) -> Socket {
        match self {
            Self::Open(socket) => {
                let name = (is_ip(name) == 0).then(|| name.to_string());
                TlsSocket::wrap(socket, host, TlsOptions { servername: name, ..Default::default() }).into()
            }
            Self::Refused(said) => {
                let said = Rc::new(RefCell::new(Some(Bytes::from(said))));
                Duplex::new(
                    DuplexOptions::new()
                        .read(move |d, _| {
                            if let Some(said) = said.take() {
                                d.push(said);
                                d.push_eof();
                            }
                        })
                        .write(|_, _, done| done.ok()),
                )
                .into()
            }
        }
    }
}

fn destroy(socket: &Socket) {
    // It may still say it was reset; nobody waits for that.
    socket.on_error(|_| {});
    socket.destroy();
}
fn ended() -> Error {
    Error::new("Proxy connection ended before receiving CONNECT response")
}
fn head_end(got: &[u8]) -> Option<usize> {
    got.windows(4).position(|w| w == b"\r\n\r\n")
}
/// The status of the answer, once its lines are looked at.
fn status(said: &[u8]) -> Result<u16> {
    let head: String = said[..head_end(said).unwrap_or(said.len())].iter().map(|b| char::from(b & 0x7f)).collect();
    let mut lines = head.split("\r\n");
    let first = lines.next().filter(|l| !l.is_empty()).ok_or_else(|| Error::new("No header received from proxy CONNECT response"))?;
    if let Some(line) = lines.find(|l| !l.is_empty() && !l.contains(':')) {
        return Err(Error::new(format!("Invalid header from proxy CONNECT response: \"{line}\"")));
    }
    Ok(first.split(' ').nth(1).and_then(|s| s.trim().parse().ok()).unwrap_or(0))
}
