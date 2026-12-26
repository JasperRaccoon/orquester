//! Port of apps/daemon/src/agent-host/server/http-server.ts
//!
//! Agent host: the HTTP-over-unix-socket API the daemon proxies (spec §3.1, §6.1–§6.3, §8).
//!
//! Plain `rt::http`, not Fastify: the §6.3 stream charges its 8 MiB budget on the socket's own `drain`, which means the route needs the raw
//! `ServerResponse`. Everything else here is a thin translation of an HTTP request into one orchestrator call.
//!
//! Auth is the 0600 token file, compared in constant time. `GET /health` is answered **only after the command gate opens** (§3.1), so "the
//! socket answers" and "the host can take work" are the same fact: the daemon's probe is the readiness probe.
use indexmap::IndexMap;
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_index_1::agent_host::server::stream::ThreadStream;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::{HostThreadStore, Orchestrator};
use orq_agent_host_support_1::agent_host::host_protocol::{RetireHostResponse, SessionToolsRefreshRequest, SessionToolsRefreshResponse};
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentHostStopResponse;
use rt::events::Subscription;
use rt::http::Server;
use rt::{LocalBoxFuture, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `POST /stop`'s hook ([`AgentHostServerOptions::on_stop`]).
pub type OnHostStop = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<AgentHostStopResponse>>>;
/// `POST /retire`'s and `POST /unretire`'s hook ([`AgentHostServerOptions::on_retire`]).
pub type OnHostRetire = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<RetireHostResponse>>>;
/// `(thread_id, body)`: applies a thread's new session-tool manifest ([`AgentHostServerOptions::session_tools_refresh`]).
pub type SessionToolsRefresh = Rc<dyn Fn(&str, SessionToolsRefreshRequest) -> LocalBoxFuture<'static, Result<SessionToolsRefreshResponse>>>;

/// [`create_agent_host_server`]'s input.
#[derive(Clone)]
pub struct AgentHostServerOptions {
    pub orchestrator: Rc<dyn Orchestrator>,
    /// The store, plus the staging dir its implementation exposes beyond the `ThreadStore` seam (`pending_attachments_dir`): a `.part` file
    /// written there is swept by the §5.1 1 h sweep, one written into `<appdir>/tmp` is swept by nothing.
    pub store: Rc<dyn HostThreadStore>,
    pub logger: Rc<dyn AdapterLogger>,
    pub host_instance_id: String,
    pub token: String,
    pub socket_path: String,
    /// `<appdir>/tmp`: `/tmp` is unavailable under `ProtectSystem=strict`.
    pub tmp_dir: String,
    /// Collapsed to `~` in any message that leaves the host (§3.1 redaction). Empty: none.
    pub home_dirs: Vec<String>,
    /// Exact secrets the host injected, masked wherever they surface. Empty: none.
    pub secret_literals: Vec<String>,
    /// Confines the optional `cwd` of `POST /providers/:id/refresh` (§4.6.4), which otherwise becomes an arbitrary spawn cwd and readdir root.
    /// `None`: every cwd is taken.
    pub is_allowed_cwd: Option<Rc<dyn Fn(&str) -> bool>>,
    pub started_at: String,
    /// `None`: this process's.
    pub pid: Option<i64>,
    /// See `AgentHostHealthResponse::code_stamp`.
    pub code_stamp: Option<String>,
    /// Called by `POST /stop`: writes the §3.3 markers before the response.
    pub on_stop: OnHostStop,
    /// Starts teardown only after the 200 response has been flushed.
    pub after_stop_response: Option<Rc<dyn Fn()>>,
    /// A watcher handle the provider registry's demand gate counts (§3.2). `Subscription::off` releases it; dropping it does not.
    pub add_provider_watcher: Option<Rc<dyn Fn() -> Subscription>>,
    /// Unified MCP design 2026-10-15 §9.3: apply a thread's new session-tool manifest (`agent_host_routes::session_tools_refresh`). `None`: the
    /// route is not served (route-miss 404).
    pub session_tools_refresh: Option<SessionToolsRefresh>,
    /// Host updates (spec 2026-11-01 P2.3 R20): this host's generation on `/health`. `None`: 0.
    pub generation: Option<i64>,
    /// Host updates (P2.3 R18, R21): `POST /retire` and `POST /unretire`: the orchestrator's, plus the host's shared caches (the thread index, the
    /// provider-snapshot cache). `None`: the orchestrator's alone.
    pub on_retire: Option<OnHostRetire>,
    pub on_unretire: Option<OnHostRetire>,
}

/// An open stream that opted into on-demand agent rows.
struct AgentRowStream {
    thread_id: String,
    stream: Rc<ThreadStream>,
}

/// What TS's `createAgentHostServer` closes over: shared by the request listener and [`AgentHostServer`]. It never holds the [`Server`], whose
/// listener holds it. No `RefCell` borrow outlives a call into a stream: a close comes back here through `on_close`.
struct ServerState {
    options: AgentHostServerOptions,
    expected_auth: String,
    /// The open streams, in order of opening, and the thread each follows (host updates P2.3 R19: a release ends them).
    streams: RefCell<Vec<(Rc<ThreadStream>, String)>>,
    /// The open streams that opted into on-demand agent rows, by their `stream_id`.
    agent_row_streams: RefCell<IndexMap<String, AgentRowStream>>,
    /// Mirrors the command gate for the error mapping: `Orchestrator::ready` is a promise, and a failed request is answered synchronously.
    host_ready: Cell<bool>,
}

/// The server [`create_agent_host_server`] makes.
pub struct AgentHostServer {
    /// The HTTP server itself. Keep-alive, headers and request timeouts are off: the stream keeps its own heartbeat, and a socket that goes
    /// quiet is the client's business, not the host's.
    pub server: Server,
    state: Rc<ServerState>,
}

/// A server that does not listen yet ([`AgentHostServer::listen`]).
pub fn create_agent_host_server(options: AgentHostServerOptions) -> Rc<AgentHostServer> {
    todo!()
}

impl AgentHostServer {
    /// Binds the socket at `socket_path` with mode 0600, over a stale one a dead host left. Fails with the server's `listen` error.
    pub async fn listen(&self) -> Result<()> {
        todo!()
    }
    /// Ends every open stream, closes the server with its connections, and removes the socket file. Never fails.
    pub async fn close(&self) {
        todo!()
    }
    /// Host updates (P2.3 R19): end every open event stream of a thread this host released: its clients re-read it from the host that adopts it.
    pub fn end_thread_streams(&self, thread_id: &str) {
        todo!()
    }
}
