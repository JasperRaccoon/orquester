//! Port of apps/daemon/src/boxes/agent-ssh/proxy-server.ts
//!
//! The daemon end of every `orq-<name>` alias's ProxyCommand (spec 2026-11-22 §4.3): a Unix socket (`ssh_proxy_socket_path`, 0600) where the helper
//! (`ssh_proxy_helper.rs`) writes one [`SshProxyRequest`] line, reads one `SshProxyResponse` line, and then carries raw SSH bytes. The decision and
//! the upstream (an `ssh` channel to orq-agent's built-in server, or `open_tcp(22)` to the box's sshd) are the caller's (`open`); this module only
//! frames, answers and pipes.
//!
//! Like the box relay sockets, it is unauthenticated local control (spec §7.3): mode 0600 in the appdir, so only the daemon's user reaches it. A stale
//! socket file from a crash is replaced.
use super::service::AgentSshLogger;
use orq_api_5::api_pkg::{SSH_PROXY_PROTOCOL_VERSION, SshProxyErrorCode, SshProxyRefusal, SshProxyRequest, SshProxyResponse, SshProxyVia};
use rt::events::Subscription;
use rt::fs::{self, MkdirOptions};
use rt::net::{Server, ServerOptions, Socket, create_server};
use rt::stream::{Bytes, Duplex};
use rt::time::set_timeout;
use rt::{Error, LocalBoxFuture, Result, json, path, re, stream};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// Longest first line accepted (a request is well under 300 bytes).
const MAX_REQUEST_BYTES: usize = 4096;
/// How long a client may take to send its first line before it is dropped.
const REQUEST_TIMEOUT_MS: i64 = 10_000;

/// The answer to one request.
#[derive(Clone)]
pub enum SshProxyOutcome {
    /// `ok: true`
    Open { via: SshProxyVia, stream: Duplex },
    /// `ok: false`
    Refused(SshProxyRefusal),
}

/// The constructor argument of [`SshProxyServer`].
#[derive(Clone)]
pub struct SshProxyServerOptions {
    pub socket_path: String,
    /// Authorize the request and open its upstream. Must not fail (an error answers `SSH_UNAVAILABLE`).
    pub open: Rc<dyn Fn(SshProxyRequest) -> LocalBoxFuture<'static, Result<SshProxyOutcome>>>,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn AgentSshLogger>>,
}

/// A request line as the helper writes it; `None` for anything else.
pub fn parse_ssh_proxy_request(line: &str) -> Option<SshProxyRequest> {
    let value = json::parse(line).ok()?;
    let record = value.as_object()?;
    if record.get("v")?.as_f64()? != SSH_PROXY_PROTOCOL_VERSION as f64 {
        return None;
    }
    let alias = record.get("alias")?.as_str().filter(|alias| re!(r"^[a-z0-9][a-z0-9-]{0,80}$").test(alias))?;
    let thread_id = match record.get("threadId") {
        None => None,
        Some(thread_id) => Some(thread_id.as_str().filter(|id| re!(r"^[A-Za-z0-9._-]{1,128}$").test(id))?),
    };
    Some(SshProxyRequest { v: SSH_PROXY_PROTOCOL_VERSION, alias: alias.to_owned(), thread_id: thread_id.map(str::to_owned) })
}

fn answer(socket: &Socket, response: &SshProxyResponse) {
    socket.write(format!("{}\n", json::stringify(response)));
}
fn refuse(socket: &Socket, mut refusal: SshProxyRefusal) {
    refusal.fix = refusal.fix.filter(|fix| !fix.is_empty());
    answer(socket, &SshProxyResponse::Refused(refusal));
    socket.end();
}
fn bad_request(socket: &Socket, message: &str) {
    refuse(socket, SshProxyRefusal { code: SshProxyErrorCode::BadRequest, message: message.to_owned(), fix: None });
}

/// The proxy socket.
pub struct SshProxyServer {
    this: Weak<Self>,
    options: SshProxyServerOptions,
    server: RefCell<Option<Server>>,
    clients: RefCell<Vec<Socket>>,
}
impl SshProxyServer {
    /// Nothing listens until [`Self::start`].
    pub fn new(options: SshProxyServerOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self { this: this.clone(), options, server: RefCell::default(), clients: RefCell::default() })
    }
    /// Replace a stale socket file and listen (0600). Fails when the path is something else than a socket, or cannot be listened on.
    pub async fn start(&self) -> Result<()> {
        let socket_path = &self.options.socket_path;
        fs::mkdir(&path::dirname(socket_path), MkdirOptions::new().recursive(true).mode(0o700)).await?;
        if let Err(error) = self.remove_stale().await
            && error.code() != Some("ENOENT")
        {
            return Err(error);
        }
        let this = self.this.clone();
        let server = create_server(ServerOptions { allow_half_open: true, ..Default::default() }, move |socket| {
            if let Some(this) = this.upgrade() {
                this.serve(socket);
            }
        });
        server.listen(socket_path.as_str()).await?;
        fs::chmod(socket_path, 0o600).await?;
        let logger = self.options.logger.clone();
        server.on_error(move |error| {
            if let Some(logger) = &logger {
                logger.warn("agent SSH proxy socket error", &Map::from_iter([("error".to_owned(), Value::from(error.message()))]));
            }
        });
        self.server.replace(Some(server));
        Ok(())
    }
    async fn remove_stale(&self) -> Result<()> {
        let socket_path = &self.options.socket_path;
        if !fs::lstat(socket_path).await?.is_socket() {
            return Err(Error::new(format!("{socket_path} exists and is not a socket")));
        }
        fs::unlink(socket_path).await
    }
    /// Drop every client, stop listening and remove the socket file.
    pub async fn close(&self) {
        let server = self.server.take();
        let clients = self.clients.borrow().clone();
        for client in clients {
            client.destroy();
        }
        if let Some(server) = server {
            _ = server.close().await;
        }
        _ = fs::unlink(&self.options.socket_path).await;
    }

    fn serve(self: Rc<Self>, socket: &Socket) {
        self.clients.borrow_mut().push(socket.clone());
        {
            let (this, client) = (self.this.clone(), socket.clone());
            socket.once_close(move || {
                if let Some(this) = this.upgrade() {
                    this.clients.borrow_mut().retain(|other| !other.ptr_eq(&*client));
                }
            });
        }
        let client = socket.clone();
        socket.on_error(move |_| client.destroy());
        let client = socket.clone();
        let timer = set_timeout(REQUEST_TIMEOUT_MS, move || client.destroy()).unref();
        let buffered: RefCell<Vec<u8>> = RefCell::default();
        let listener: Rc<RefCell<Option<Subscription>>> = Rc::default();
        let (this, client, own) = (self.this.clone(), socket.clone(), listener.clone());
        let off = move || {
            if let Some(listener) = own.take() {
                listener.off();
            }
        };
        let subscription = socket.on_data(move |chunk| {
            let mut buffered = buffered.borrow_mut();
            buffered.extend_from_slice(chunk);
            let Some(newline) = buffered.iter().position(|byte| *byte == b'\n') else {
                if buffered.len() > MAX_REQUEST_BYTES {
                    off();
                    timer.clear();
                    bad_request(&client, "The proxy request line is too long.");
                }
                return;
            };
            off();
            client.pause();
            timer.clear();
            let mut line = std::mem::take(&mut *buffered);
            let early = line.split_off(newline + 1);
            line.truncate(newline);
            let Some(request) = parse_ssh_proxy_request(&stream::text(&line)) else {
                bad_request(&client, "The proxy request was not understood; the Orquester ssh config may be from another version.");
                return;
            };
            if let Some(this) = this.upgrade() {
                rt::spawn(this.connect(client.clone(), request, early.into())).detach();
            }
        });
        listener.replace(Some(subscription));
    }

    async fn connect(self: Rc<Self>, socket: Socket, request: SshProxyRequest, early: Bytes) {
        let alias = request.alias.clone();
        let outcome = (self.options.open)(request).await.unwrap_or_else(|_| {
            let message = format!("{alias} could not be reached.");
            SshProxyOutcome::Refused(SshProxyRefusal { code: SshProxyErrorCode::SshUnavailable, message, fix: None })
        });
        let (via, upstream) = match outcome {
            SshProxyOutcome::Open { via, stream } => (via, stream),
            SshProxyOutcome::Refused(refusal) => {
                if !socket.destroyed() {
                    refuse(&socket, refusal);
                }
                return;
            }
        };
        if socket.destroyed() {
            upstream.destroy();
            return;
        }
        answer(&socket, &SshProxyResponse::Ok { via });
        if !early.is_empty() {
            upstream.write(early);
        }
        // Half-open both ways: ssh's end of input travels on and the answer still comes back.
        socket.pipe(&upstream);
        upstream.pipe(socket.as_duplex());
        let client = socket.clone();
        upstream.on_error(move |_| client.destroy());
        let other = upstream.clone();
        socket.once_close(move || other.destroy());
        let client = socket.clone();
        upstream.once_close(move || client.end());
        socket.resume();
    }
}
