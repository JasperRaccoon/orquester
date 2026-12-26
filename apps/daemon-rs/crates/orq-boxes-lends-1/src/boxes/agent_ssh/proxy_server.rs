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
use orq_api_5::api_pkg::{SshProxyRefusal, SshProxyRequest, SshProxyVia};
use rt::stream::Duplex;
use rt::{LocalBoxFuture, Result};
use std::rc::{Rc, Weak};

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
    todo!()
}

/// The proxy socket.
pub struct SshProxyServer {
    this: Weak<Self>,
    options: SshProxyServerOptions,
}
impl SshProxyServer {
    /// Nothing listens until [`Self::start`].
    pub fn new(options: SshProxyServerOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self { this: this.clone(), options })
    }
    /// Replace a stale socket file and listen (0600). Fails when the path is something else than a socket, or cannot be listened on.
    pub async fn start(&self) -> Result<()> {
        todo!()
    }
    /// Drop every client, stop listening and remove the socket file.
    pub async fn close(&self) {
        todo!()
    }
}
