//! Port of apps/daemon/src/agent-host/server/http-server.ts
//!
//! Agent host: the HTTP-over-unix-socket API the daemon proxies (spec §3.1, §6.1–§6.3, §8).
//!
//! Plain `rt::http`, not Fastify: the §6.3 stream charges its 8 MiB budget on the socket's own `drain`, which means the route needs the raw
//! `ServerResponse`. Everything else here is a thin translation of an HTTP request into one orchestrator call.
//!
//! Auth is the 0600 token file, compared in constant time. `GET /health` is answered **only after the command gate opens** (§3.1), so "the
//! socket answers" and "the host can take work" are the same fact: the daemon's probe is the readiness probe.
use indexmap::{IndexMap, IndexSet};
use orq_adapters_2::agent_host::adapters::is_agent_adapter_id;
use orq_agent_host_1::agent_host::mcp_apps::is_mcp_app_operation;
use orq_agent_host_1::agent_host::services::{AttachmentPutInput, ProviderRefreshInput};
use orq_agent_host_boxes_1::agent_host::adapter::AdapterLogger;
use orq_agent_host_index_1::agent_host::server::extra_routes::AttachmentPathResponse;
use orq_agent_host_index_1::agent_host::server::stream::{
    AgentRowsOutcome, ThreadStream, ThreadStreamAgentRows, ThreadStreamCloseReason, ThreadStreamOptions, create_thread_stream,
};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::{AgentChatCommandError, invalid_command, status_for_code, thread_not_found};
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::{
    HostThreadStore, Orchestrator, ThreadReadOptions, ThreadSubscription, TurnDiffOptions, UpdateThreadInput,
};
use orq_agent_host_store_1::agent_host::orchestration::ownership::EnterThreadOptions;
use orq_agent_host_support_1::agent_host::host_protocol::{
    AGENT_HOST_AUTH_HEADER, AGENT_HOST_CAPABILITIES, AGENT_HOST_PROTOCOL_VERSION, AdoptThreadResponse, AgentHostHealthResponse,
    AgentHostHoldGoalsResponse, AgentHostProfileLeasesResponse, AgentHostRecycleOpenCodeResponse, AgentHostResumeGoalSessionsResponse,
    AppendThreadNoticeRequest, CreateHostThreadRequest, ForkHostThreadRequest, RetireHostResponse, SessionToolsManifest, SessionToolsRefreshRequest,
    SessionToolsRefreshResponse, SetThreadIdentityRequest, agent_host_routes,
};
use orq_agent_host_support_1::agent_host::support::stderr::{RedactOptions, redact_stderr};
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineExceededError, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AGENT_ROWS_MAX_AGENTS, AGENT_ROWS_QUERY_PARAM, AgentAdapterId, AgentChatCommandName, AgentChatErrorCode, AgentChatErrorEnvelope,
    AgentChatStreamFrame, AgentHostStopResponse, AgentProvidersResponse, AgentRowsMode, AgentRowsRequest, AgentRowsResponse, DEADLINE_REFUSAL_REASON,
    MAX_TURN_FILE_BYTES, McpAppOperation, THREAD_HISTORY_DEFAULT_TURNS, THREAD_HISTORY_MAX_TURNS, THREAD_ITEM_OUTPUT_WINDOW_DEFAULT_BYTES,
    THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES, THREAD_PROMPTS_DEFAULT_LIMIT, THREAD_PROMPTS_MAX_LIMIT, THREAD_SEARCH_MAX_QUERY_CHARS,
    THREAD_SEARCH_MAX_RESULTS, ThreadHistoryQuery, ThreadItemOutputWindowQuery, ThreadItemResponse, ThreadPromptsQuery, ThreadReadResponse,
    ThreadReadWindow, ThreadSearchQuery, agent_rows_mode_of, thread_head_query_of, thread_head_query_problem,
};
use rt::events::Subscription;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::http::{IncomingMessage, Server, ServerResponse};
use rt::time::{now_ms, set_timeout};
use rt::uri::decode_uri_component;
use rt::url::{Url, UrlSearchParams};
use rt::{Error, LocalBoxFuture, Result, crypto, json, num, path, str16};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Command bodies are small; §4.1 caps `input` at 120 000 characters.
const MAX_JSON_BODY_BYTES: usize = 4 * 1024 * 1024;

/// How long `GET /health` waits on the command gate before answering 503. Comfortably inside the daemon's own
/// `AGENT_HOST_PREPARED_TIMEOUT_MS` (120 s), so a slow-but-healthy start still reports ready, while a gate that never opens fails rather than
/// hanging the probe.
const HEALTH_GATE_TIMEOUT_MS: i64 = 30_000;

/// `POST /goals/resume-sessions`: more threads than any host serves at once.
const MAX_RESUME_GOAL_SESSIONS: usize = 1_000;

/// `GET /search` without a `limit`.
const DEFAULT_SEARCH_RESULTS: i64 = 20;

/// A `POST …/agent-rows` agent id: a roster id, never anything a fold could not hold.
const MAX_AGENT_ID_CHARS: usize = 512;

/// A Windows named pipe has no file, no directory and no mode.
const PIPE_PREFIX: &str = r"\\.\pipe\";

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
    /// Exact secrets the host injected, masked wherever they surface. Shared with the host, which adds to it as it hands them out. Empty: none.
    pub secret_literals: Rc<RefCell<Vec<String>>>,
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

/// One open event stream and the thread it follows.
struct OpenStream {
    thread_id: String,
    stream: Rc<ThreadStream>,
}

/// What TS's `createAgentHostServer` closes over: shared by the request listener and [`AgentHostServer`]. It never holds the [`Server`], whose
/// listener holds it. No `RefCell` borrow outlives a call into a stream: a close comes back here through `on_close`.
struct ServerState {
    options: AgentHostServerOptions,
    expected_auth: String,
    /// The open streams in order of opening, by a number of this server's own, and the thread each follows (host updates P2.3 R19: a release ends
    /// them).
    streams: RefCell<IndexMap<u64, OpenStream>>,
    next_stream: Cell<u64>,
    /// The open streams that opted into on-demand agent rows, by their `stream_id`.
    agent_row_streams: RefCell<IndexMap<String, OpenStream>>,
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

fn constant_time_equals(left: &str, right: &str) -> bool {
    let (a, b) = (left.as_bytes(), right.as_bytes());
    if a.len() != b.len() {
        // Still compare something of equal length so the failure costs the same.
        let mut padded = b.to_vec();
        padded.resize(a.len(), 0);
        let _ = crypto::timing_safe_equal(a, &padded);
        return false;
    }
    crypto::timing_safe_equal(a, b).unwrap_or(false)
}

/// `Number.parseInt(request.headers["content-length"] ?? "", 10)`: NaN, or infinite, when it says nothing.
fn declared_length(request: &IncomingMessage) -> f64 {
    num::parse_int(&request.header("content-length").unwrap_or_default(), 10)
}

async fn read_json_body(request: &IncomingMessage) -> Result<Value> {
    let declared = declared_length(request);
    if declared.is_finite() && declared > MAX_JSON_BODY_BYTES as f64 {
        return Err(invalid_command("Request body is too large.").into());
    }
    let mut body: Vec<u8> = Vec::new();
    let mut chunks = request.iter();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        if body.len() + chunk.len() > MAX_JSON_BODY_BYTES {
            return Err(invalid_command("Request body is too large.").into());
        }
        body.extend_from_slice(&chunk);
    }
    if body.is_empty() {
        return Ok(json!({}));
    }
    json::parse_bytes(&body).map_err(|_| invalid_command("Request body is not valid JSON.").into())
}

/// `body as T` for a request whose fields the orchestrator checks itself: anything but an object has none of them.
fn request_of<T: DeserializeOwned + Default>(body: Value) -> T {
    // An array too: serde would read its items as the fields in order.
    if !body.is_object() {
        return T::default();
    }
    json::from_value(body).unwrap_or_default()
}

fn send_json<T: Serialize + ?Sized>(response: &ServerResponse, status: i64, body: &T) -> Result<()> {
    let payload = json::stringify(body);
    response.set_status_code(status);
    response.set_header("content-type", "application/json; charset=utf-8")?;
    response.set_header("content-length", payload.len().to_string())?;
    response.end_with(payload);
    Ok(())
}

/// `sendJson(response, status, { error: { code, message } })`.
fn send_refusal(response: &ServerResponse, status: i64, code: AgentChatErrorCode, message: impl Into<String>) -> Result<()> {
    send_json(response, status, &AgentChatErrorEnvelope::new(code, message))
}

/// A thread id becomes a directory name (`threads/<id>/`), the target of a recursive `rm` on delete and the `launch.json` path. The daemon mints
/// UUIDs and gates every per-session route on its own tab record, so nothing reachable violates this today; but the host is a separate process
/// with its own trust boundary, and `[^/]+` in the route regex happily matches a percent-encoded `..`. One guard at the boundary is cheaper than
/// trusting every future caller.
fn is_safe_thread_id(value: &str) -> bool {
    rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$").test(value) && !value.split(['/', '\\']).any(|part| part == "..")
}

/// An integer query parameter clamped to `[min, max]`. Absent or unparseable answers `fallback`: a page size is a preference, never a reason to
/// refuse.
fn clamped_int_param(params: &UrlSearchParams, name: &str, min: i64, max: i64, fallback: i64) -> i64 {
    let value = params.get(name).map_or(f64::NAN, |raw| num::parse_int(raw, 10));
    if !value.is_finite() {
        return fallback;
    }
    (value as i64).max(min).min(max)
}

/// A query parameter that is there and not empty.
fn non_empty_param(params: &UrlSearchParams, name: &str) -> Option<String> {
    json::non_empty(params.get(name)).map(str::to_owned)
}

/// `?agentRows=on-demand` ([`AGENT_ROWS_QUERY_PARAM`]); any other value asks for nothing.
fn parse_agent_rows(params: &UrlSearchParams) -> Option<AgentRowsMode> {
    agent_rows_mode_of(params.get(AGENT_ROWS_QUERY_PARAM))
}

/// The body of `POST …/agent-rows`, validated; fails with `INVALID_COMMAND`. The ids come back without repeats.
fn parse_agent_rows_request(body: &Value) -> Result<AgentRowsRequest> {
    let Some(stream_id) = json::get_str(body, &["streamId"]).filter(|id| !id.is_empty() && str16::len(id) <= 128) else {
        return Err(invalid_command("`streamId` is required.").into());
    };
    let agent_ids = json::get_array(body, &["agentIds"]).filter(|ids| !ids.is_empty() && ids.len() <= AGENT_ROWS_MAX_AGENTS).and_then(|ids| {
        ids.iter().map(|id| id.as_str().filter(|id| !id.is_empty() && str16::len(id) <= MAX_AGENT_ID_CHARS)).collect::<Option<IndexSet<&str>>>()
    });
    let Some(agent_ids) = agent_ids else {
        return Err(invalid_command(format!("`agentIds` must be 1-{AGENT_ROWS_MAX_AGENTS} non-empty agent ids.")).into());
    };
    Ok(AgentRowsRequest { stream_id: stream_id.to_owned(), agent_ids: agent_ids.into_iter().map(str::to_owned).collect() })
}

fn parse_after(params: &UrlSearchParams) -> Result<Option<i64>> {
    let Some(raw) = params.get("after") else { return Ok(None) };
    let value = num::parse_int(raw, 10);
    if !value.is_finite() || value < 0.0 {
        return Err(invalid_command("`after` must be a non-negative integer.").into());
    }
    Ok(Some(value as i64))
}

/// `?window=` of `GET …/thread` ([`ThreadReadWindow`]); anything else is the whole window, as before.
fn parse_read_window(params: &UrlSearchParams) -> Option<ThreadReadWindow> {
    params.get("window").and_then(ThreadReadWindow::from_name)
}

/// The window `GET …/items/:itemId/output` is asked for, or `None` when neither `offset` nor `maxBytes` is present: the whole join, as the route
/// answered before windows. `offset` must be decimal digits, given once (a 400 otherwise: an empty or a repeated one names no place to start);
/// one too large to be a safe integer is past any join's end, and reads as the end. `maxBytes` is a preference, clamped and defaulted like a page
/// size: a repeated one takes its first value, as every page size here does. The daemon forwards both verbatim, so these rules are the only ones.
fn parse_item_output_window(params: &UrlSearchParams) -> Result<Option<ThreadItemOutputWindowQuery>> {
    let offsets = params.get_all("offset");
    if offsets.is_empty() && !params.has("maxBytes") {
        return Ok(None);
    }
    if offsets.len() > 1 {
        return Err(invalid_command("`offset` must be given once.").into());
    }
    let mut offset = 0;
    if let Some(raw_offset) = offsets.first() {
        if !rt::re!(r"^\d+$").test(raw_offset) {
            return Err(invalid_command("`offset` must be a non-negative integer.").into());
        }
        offset = num::safe_int(num::number(raw_offset)).unwrap_or(9_007_199_254_740_991);
    }
    let max_bytes = clamped_int_param(
        params,
        "maxBytes",
        1,
        THREAD_ITEM_OUTPUT_WINDOW_MAX_BYTES as i64,
        THREAD_ITEM_OUTPUT_WINDOW_DEFAULT_BYTES as i64,
    );
    Ok(Some(ThreadItemOutputWindowQuery { offset: Some(offset), max_bytes: Some(max_bytes) }))
}

/// The refresh's manifest, or `None` for a body without a whole one.
fn parse_session_tools_manifest(body: &Value) -> Option<SessionToolsManifest> {
    let strings = |key: &str| {
        json::get_array(body, &["manifest", key])?.iter().map(|item| item.as_str().map(str::to_owned)).collect::<Option<Vec<String>>>()
    };
    Some(SessionToolsManifest {
        tools: strings("tools")?,
        instructions: json::get_str(body, &["manifest", "instructions"])?.to_owned(),
        deny: strings("deny")?,
        toolsets: None,
        seq: json::get_num(body, &["manifest", "seq"]).filter(|seq| seq.is_finite()).map(|seq| seq as i64),
        epoch: json::get_str(body, &["manifest", "epoch"]).filter(|epoch| str16::len(epoch) <= 128).map(str::to_owned),
    })
}

/// A server that does not listen yet ([`AgentHostServer::listen`]).
pub fn create_agent_host_server(options: AgentHostServerOptions) -> Rc<AgentHostServer> {
    let state = Rc::new(ServerState {
        expected_auth: format!("Bearer {}", options.token),
        options,
        streams: RefCell::default(),
        next_stream: Cell::new(0),
        agent_row_streams: RefCell::default(),
        host_ready: Cell::new(false),
    });

    let (gate, opened) = (state.options.orchestrator.ready(), state.clone());
    rt::spawn(async move {
        // A failed gate is not readiness; every command answers with the gate's own error anyway.
        if gate.await.is_ok() {
            opened.host_ready.set(true);
        }
    })
    .detach();

    let handler = state.clone();
    let server = rt::http::create_server(move |request, response| {
        let (state, request, response) = (handler.clone(), request.clone(), response.clone());
        rt::spawn(async move {
            let Err(error) = state.route(&request, &response).await else { return };
            if response.headers_sent() {
                response.end();
                state.options.logger.warn("agent-host: request failed after headers were sent", Some((&error).into()));
                return;
            }
            let _ = state.send_error(&response, &error);
        })
        .detach();
    });
    // The stream keeps its own heartbeat; a socket that goes quiet is the client's business, not the host's.
    server.set_keep_alive_timeout(0);
    server.set_headers_timeout(0);
    server.set_request_timeout(0);

    Rc::new(AgentHostServer { server, state })
}

impl AgentHostServer {
    /// Binds the socket at `socket_path` with mode 0600, over a stale one a dead host left. Fails with the server's `listen` error.
    pub async fn listen(&self) -> Result<()> {
        let socket_path = &self.state.options.socket_path;
        let is_file = !socket_path.starts_with(PIPE_PREFIX);
        if is_file {
            fs::mkdir(&path::dirname(socket_path), MkdirOptions::RECURSIVE).await?;
            // A stale socket from a host that died without cleaning up would make `listen` fail with EADDRINUSE; the daemon has already
            // established that nothing answers on it.
            let _ = fs::unlink(socket_path).await;
        }
        // `chmod` after `listen` leaves a window where the socket carries umask perms (`srwxr-xr-x` at the usual 022) and another local user can
        // `connect()`. They would still need the 0600 token, but the window is avoidable: create it under a 0077 umask and restore afterwards.
        let previous_umask = rt::process::umask(0o077);
        let listening = self.server.listen(socket_path).await;
        rt::process::umask(previous_umask);
        listening?;
        if is_file {
            let _ = fs::chmod(socket_path, 0o600).await;
        }
        Ok(())
    }
    /// Ends every open stream, closes the server with its connections, and removes the socket file. Never fails.
    pub async fn close(&self) {
        for stream in self.open_streams(None) {
            stream.close(ThreadStreamCloseReason::Host);
        }
        self.state.streams.borrow_mut().clear();
        let closed = self.server.close();
        // Long-lived NDJSON responses would otherwise hold `close()` open, the same reason the daemon calls `close_all_connections` on shutdown.
        self.server.close_all_connections();
        let _ = closed.await;
        let socket_path = &self.state.options.socket_path;
        if !socket_path.starts_with(PIPE_PREFIX) {
            let _ = fs::unlink(socket_path).await;
        }
    }
    /// Host updates (P2.3 R19): end every open event stream of a thread this host released: its clients re-read it from the host that adopts it.
    pub fn end_thread_streams(&self, thread_id: &str) {
        for stream in self.open_streams(Some(thread_id)) {
            stream.close(ThreadStreamCloseReason::Host);
        }
    }
    /// The open streams, of one thread or of all, copied out: a close takes the stream off the list.
    fn open_streams(&self, thread_id: Option<&str>) -> Vec<Rc<ThreadStream>> {
        let streams = self.state.streams.borrow();
        streams.values().filter(|open| thread_id.is_none_or(|id| open.thread_id == id)).map(|open| open.stream.clone()).collect()
    }
}

impl ServerState {
    fn redact_message(&self, message: &str) -> String {
        redact_stderr(message, RedactOptions { home_dirs: &self.options.home_dirs, literals: &self.options.secret_literals.borrow() })
    }

    fn send_error(&self, response: &ServerResponse, error: &Error) -> Result<()> {
        if let Some(refused) = error.downcast_ref::<AgentChatCommandError>() {
            return send_json(response, status_for_code(refused.code), &refused.to_envelope());
        }
        // E9: a deadline is a REFUSAL, not an internal fault. Falling through to the 500 below told the client `COMMAND_REJECTED` with a status
        // that §6.2 gives no retry rule for, so a slow first provider probe looked like a host bug.
        //
        // Which refusal depends on why we were waiting. Before the command gate opens, the host is still booting: §6.2 says `HOST_UNAVAILABLE`,
        // whose contract is "retry the same `commandId` once the host is back", and whose rejection is deliberately NOT recorded as a receipt.
        // After the gate, the host is up and this one step ran out of time, which is a 409 the client may surface and retry as a new command.
        if error.is::<DeadlineExceededError>() {
            let code = if self.host_ready.get() { AgentChatErrorCode::CommandRejected } else { AgentChatErrorCode::HostUnavailable };
            let mut refusal = AgentChatErrorEnvelope::new(code, self.redact_message(error.message()));
            // Marked, so a client tells this refusal of the moment from the thread's own.
            refusal.error.detail = (code == AgentChatErrorCode::CommandRejected).then(|| json!({ "reason": DEADLINE_REFUSAL_REASON }));
            return send_json(response, status_for_code(code), &refusal);
        }
        self.options.logger.error("agent-host: unhandled request failure", Some(error.into()));
        // An unexpected `ENOENT … '/var/lib/orquester/daemon/agent/threads/<id>/meta.json'` would otherwise reach the browser verbatim: the stderr
        // path collapses home paths and masks token shapes, and this is the one place the redaction boundary was asymmetric.
        send_refusal(response, 500, AgentChatErrorCode::CommandRejected, self.redact_message(error.message()))
    }

    async fn handle_attachment_upload(
        &self,
        request: &IncomingMessage,
        response: &ServerResponse,
        thread_id: &str,
        params: &UrlSearchParams,
    ) -> Result<()> {
        let too_large = || Error::from(invalid_command("Attachment exceeds the 50 MiB limit."));
        let Some(name) = non_empty_param(params, "name") else {
            return Err(invalid_command("`name` is required.").into());
        };
        let mime_type = params.get("type").map(str::to_owned);
        let declared = declared_length(request);
        // Refused before a byte is read when the declared length is already over.
        if declared.is_finite() && declared > MAX_TURN_FILE_BYTES as f64 {
            response.set_header("connection", "close")?;
            return Err(too_large());
        }
        // The staging file lives in a directory the store's own `.part` sweeper walks, so the 1 h TTL of §5.1 is a real backstop rather than dead
        // configuration: `<appdir>/tmp` is swept by nothing.
        let staging_dir = self.options.store.pending_attachments_dir().unwrap_or_else(|| self.options.tmp_dir.clone());
        fs::mkdir(&staging_dir, MkdirOptions::RECURSIVE).await?;
        let random = num::to_string_radix(num::random(), 36);
        let temp_path = path::join(&[&staging_dir, &format!("attachment-{}-{}.part", now_ms(), str16::slice_from(&random, 2))]);
        // ONE cleanup covers the whole receive AND the claim: the mid-body cap refusal and any client abort both escape the receive, and a temp
        // file left behind by either fills the one writable carve-out the appdir has.
        let claimed = async {
            let handle = fs::open_with_mode(&temp_path, "w", 0o600).await?;
            let receiving = async {
                let mut received = 0;
                let mut chunks = request.iter();
                while let Some(chunk) = chunks.next().await {
                    let chunk = chunk?;
                    received += chunk.len() as i64;
                    if received > MAX_TURN_FILE_BYTES {
                        response.set_header("connection", "close")?;
                        return Err(too_large());
                    }
                    handle.write(&chunk, None).await?;
                }
                Ok(())
            };
            let received = receiving.await;
            handle.close().await?;
            received?;
            // The bounds that matter are checked by the store against the STAT'd file, not against what the client claimed (§6.3).
            let attachment = self
                .options
                .store
                .put_attachment(AttachmentPutInput { thread_id: thread_id.to_owned(), name, mime_type, source_path: temp_path.clone() })
                .await?;
            send_json(response, 200, &attachment)
        }
        .await;
        let _ = fs::rm(&temp_path, RmOptions::FORCE).await;
        claimed
    }

    async fn route(self: &Rc<Self>, request: &IncomingMessage, response: &ServerResponse) -> Result<()> {
        let options = &self.options;
        let orchestrator = &options.orchestrator;
        let url = Url::parse_with_base(&request.url(), "http://agent-host.localhost")?;
        let params = url.search_params();
        let path = url.pathname();
        let method = request.method();
        let method = method.as_str();

        // Auth. One identical answer for every failure mode.
        if !request.header(AGENT_HOST_AUTH_HEADER).is_some_and(|header| constant_time_equals(&header, &self.expected_auth)) {
            return send_refusal(response, 401, AgentChatErrorCode::CommandRejected, "Unauthorized.");
        }

        // Readiness
        if path == agent_host_routes::HEALTH && method == "GET" {
            // Answered only after the command gate opens: a bound socket is not readiness (§8). Bounded, though: the server runs with no request
            // timeout so the long-lived stream is never cut, which would otherwise let a host whose gate never opens hang the daemon's readiness
            // probe forever instead of failing it.
            if let Err(error) = with_deadline(orchestrator.ready(), DeadlineOptions::new("agent-host/health", HEALTH_GATE_TIMEOUT_MS)).await {
                return send_refusal(response, 503, AgentChatErrorCode::HostUnavailable, self.redact_message(error.message()));
            }
            let body = AgentHostHealthResponse {
                ok: true,
                protocol_version: AGENT_HOST_PROTOCOL_VERSION,
                host_instance_id: options.host_instance_id.clone(),
                live_thread_ids: orchestrator.live_thread_ids(),
                active_turn_thread_ids: orchestrator.active_turn_thread_ids(),
                background_work_thread_ids: Some(orchestrator.background_work_thread_ids()),
                pending_wakes: Some(orchestrator.pending_wakes()),
                background_tasks: Some(orchestrator.background_tasks()),
                pid: options.pid.unwrap_or_else(rt::process::pid),
                started_at: options.started_at.clone(),
                code_stamp: Some(options.code_stamp.clone()),
                providers_revision: Some(orchestrator.providers_change_count()),
                capabilities: Some(AGENT_HOST_CAPABILITIES),
                // Host updates (P2.3 R20).
                generation: Some(options.generation.unwrap_or(0)),
                retiring: Some(orchestrator.is_retiring()),
                owned_thread_ids: orchestrator.owned_thread_ids(),
            };
            return send_json(response, 200, &body);
        }

        // Host-level
        if path == agent_host_routes::PROVIDERS && method == "GET" {
            // The demand gate counts a read as one tick of interest; the background loop stops again once nothing is watching (§3.2).
            if let Some(release) = options.add_provider_watcher.as_ref().map(|add| add()) {
                set_timeout(60_000, move || release.off()).unref();
            }
            let body = AgentProvidersResponse {
                providers: orchestrator.providers().iter().map(|provider| (**provider).clone()).collect(),
                host_instance_id: options.host_instance_id.clone(),
            };
            return send_json(response, 200, &body);
        }

        // Full-text search over every indexed thread (design 2026-09-23, C). Never a 503: without a usable index it answers `indexed: false`,
        // which is what the client renders "search is unavailable" from.
        if path == agent_host_routes::SEARCH && method == "GET" {
            // Clamped by code point, so a cut never splits a surrogate pair.
            let q = params.get("q").unwrap_or_default().chars().take(THREAD_SEARCH_MAX_QUERY_CHARS).collect();
            let limit = clamped_int_param(&params, "limit", 1, THREAD_SEARCH_MAX_RESULTS, DEFAULT_SEARCH_RESULTS);
            let project_path = non_empty_param(&params, "projectPath");
            return send_json(response, 200, &orchestrator.search_threads(ThreadSearchQuery { q, limit: Some(limit), project_path }));
        }

        // Host updates (spec 2026-11-01 P2.3 R18, R21): repeatable, no body.
        if path == agent_host_routes::RETIRE && method == "POST" {
            let body = match &options.on_retire {
                Some(on_retire) => on_retire().await?,
                None => RetireHostResponse { owned_thread_ids: orchestrator.retire().await? },
            };
            return send_json(response, 200, &body);
        }
        if path == agent_host_routes::UNRETIRE && method == "POST" {
            let body = match &options.on_unretire {
                Some(on_unretire) => on_unretire().await?,
                None => RetireHostResponse { owned_thread_ids: orchestrator.unretire().await? },
            };
            return send_json(response, 200, &body);
        }

        if path == agent_host_routes::STOP && method == "POST" {
            let body = (options.on_stop)().await?;
            if let Some(after_stop_response) = options.after_stop_response.clone() {
                response.once_finish(move || after_stop_response());
            }
            return send_json(response, 200, &body);
        }

        // Agent goals §5.7: a deploy's drain is waiting. Renews the hold lease and, once continuing goals are all that is left in the way, holds
        // every one between its turns. No body is read: the request IS the renewal.
        if path == agent_host_routes::HOLD_GOALS && method == "POST" {
            let body = AgentHostHoldGoalsResponse { held_thread_ids: orchestrator.hold_continuing_goals().await? };
            return send_json(response, 200, &body);
        }

        // Agent Profiles (spec 2026-10-18 §6.5): the prepared dirs live sessions launched from, which the daemon's preparation GC must keep. In
        // memory only; no body.
        if path == agent_host_routes::PROFILE_LEASES && method == "GET" {
            return send_json(response, 200, &AgentHostProfileLeasesResponse { prepared_dirs: orchestrator.profile_leases() });
        }

        // Agent profile §4.8: OpenCode config changed; restart its idle servers so the next turn reads it (busy ones once they go idle). An
        // optional `poolKey` narrows it to that key's servers; anything else recycles all.
        if path == agent_host_routes::RECYCLE_IDLE_OPEN_CODE && method == "POST" {
            let request_body = read_json_body(request).await?;
            let pool_key = json::non_empty(json::get_str(&request_body, &["poolKey"]));
            let result = orchestrator.recycle_idle_open_code_servers(pool_key).await?;
            return send_json(response, 200, &AgentHostRecycleOpenCodeResponse { recycled: result.recycled, deferred: result.deferred });
        }

        // Agent goals §5.7: the sessions a legacy handover stopped (on a host from before the goal hold, at a turn boundary) resumed without a
        // turn, so Codex continues each goal by itself. A malformed body is refused whole; an id that is not a safe thread id, or not this
        // host's, is skipped.
        if path == agent_host_routes::RESUME_GOAL_SESSIONS && method == "POST" {
            let request_body = read_json_body(request).await?;
            let raw = json::get_array(&request_body, &["threadIds"])
                .filter(|ids| ids.len() <= MAX_RESUME_GOAL_SESSIONS)
                .and_then(|ids| ids.iter().map(|id| id.as_str().map(str::to_owned)).collect::<Option<Vec<String>>>());
            let Some(mut thread_ids) = raw else {
                return Err(invalid_command(format!("threadIds must be an array of at most {MAX_RESUME_GOAL_SESSIONS} thread ids.")).into());
            };
            thread_ids.retain(|id| is_safe_thread_id(id));
            let body = AgentHostResumeGoalSessionsResponse { thread_ids: orchestrator.resume_goal_sessions_after_handover(&thread_ids).await? };
            return send_json(response, 200, &body);
        }

        if method == "POST"
            && let Some(refresh) = rt::re!(r"^\/providers\/([^/]+)\/refresh$").exec(path)
        {
            let name = decode_uri_component(refresh.str(1))?;
            let Some(adapter_id) = Some(name.as_str()).filter(|name| is_agent_adapter_id(name)).and_then(AgentAdapterId::from_name) else {
                return send_refusal(response, 404, AgentChatErrorCode::ThreadNotFound, format!("Unknown adapter '{name}'."));
            };
            let request_body = read_json_body(request).await?;
            // The cwd becomes a spawn cwd and a `<cwd>/.claude/skills` readdir, so it is confined the way every other path-taking route on this
            // daemon is. An out-of-root value is dropped rather than refused: a machine-level refresh is still a valid answer.
            let cwd = json::get_str(&request_body, &["cwd"]).filter(|cwd| options.is_allowed_cwd.as_ref().is_none_or(|is_allowed| is_allowed(cwd)));
            let body = orchestrator.refresh_provider(adapter_id, ProviderRefreshInput { cwd: cwd.map(str::to_owned) }).await?;
            return send_json(response, 200, &body);
        }

        // Thread-level
        if path == agent_host_routes::CREATE_THREAD && method == "POST" {
            let body = read_json_body(request).await?;
            if body.is_null() {
                // Behind the gate, as the create's own checks are.
                orchestrator.ready().await?;
                return Err(Error::type_error("Cannot read properties of null (reading 'threadId')"));
            }
            let head = orchestrator.create_thread(request_of::<CreateHostThreadRequest>(body)).await?;
            return send_json(response, 200, &head);
        }

        let Some(thread) = rt::re!(r"^\/threads\/([^/]+)(\/.*)?$").exec(path) else {
            return send_refusal(response, 404, AgentChatErrorCode::ThreadNotFound, format!("No route for {method} {path}."));
        };
        let thread_id = decode_uri_component(thread.str(1))?;
        if !is_safe_thread_id(&thread_id) {
            return send_refusal(response, 400, AgentChatErrorCode::InvalidCommand, "Malformed thread id.");
        }
        let rest = thread.get(2).unwrap_or_default();
        self.thread_route(request, response, ThreadRequest { method, path, params: &params, thread_id: &thread_id, rest }).await
    }

    /// `route`, from the thread's id on.
    async fn thread_route(self: &Rc<Self>, request: &IncomingMessage, response: &ServerResponse, asked: ThreadRequest<'_>) -> Result<()> {
        let ThreadRequest { method, path, params, thread_id, rest } = asked;
        let options = &self.options;
        let orchestrator = &options.orchestrator;

        // Host updates (P2.3 R17): a foreign thread taken in, answered once it is servable.
        if rest == "/adopt" && method == "POST" {
            return send_json(response, 200, &AdoptThreadResponse { adopted: orchestrator.adopt_thread(thread_id).await? });
        }
        // Host updates (P2.3 R16, R19): every other thread route answers 409 `THREAD_NOT_OWNED` for a thread another host owns (a release or an
        // adoption in flight is waited out first), and a request of an owned one counts in flight until it is answered: a retiring host never
        // releases a thread under it. A fork only READS its parent, which may be another host's.
        // The exit is tied to the response BEFORE the gate is awaited: a client that goes away while the request waits (a release or an adoption
        // in flight) must not leave it counted for good.
        let entering = orchestrator.enter_thread(thread_id, EnterThreadOptions { reads_foreign: rest == "/fork" });
        let entered = entering.clone();
        response.once_close(move || {
            let entered = entered.clone();
            rt::spawn(async move {
                if let Ok(exit) = entered.await {
                    exit();
                }
            })
            .detach();
        });
        let leave = entering.await?;
        if rest == "/events" && method == "GET" {
            let served = self.serve_events(response, params, thread_id).await;
            leave();
            return served;
        }

        if rest.is_empty() {
            if method == "DELETE" {
                orchestrator.delete_thread(thread_id).await?;
                return send_json(response, 200, &json!({ "ok": true }));
            }
            if method == "PUT" {
                let body = read_json_body(request).await?;
                // `seed` = the client's auto-generated first-message title (§7.7), not a rename the user typed. It must stay replaceable by a
                // provider retitle, so it is carried through rather than collapsed into one "the title changed" call.
                let input = match json::get_str(&body, &["title"]) {
                    Some(title) => UpdateThreadInput { title: Some(title.to_owned()), seed: json::get_bool(&body, &["seed"]) == Some(true) },
                    None => UpdateThreadInput::default(),
                };
                return send_json(response, 200, &orchestrator.update_thread(thread_id, input).await?);
            }
        }

        // Thread lineage (spec 2026-10-14 §6): `thread_id` is the PARENT; the body names the child and the fork point.
        if rest == "/fork" && method == "POST" {
            let body = read_json_body(request).await?;
            // The child's id becomes a directory name, as the parent's does.
            if !json::get_str(&body, &["threadId"]).is_some_and(is_safe_thread_id) {
                return send_refusal(response, 400, AgentChatErrorCode::InvalidCommand, "Malformed thread id.");
            }
            return send_json(response, 200, &orchestrator.fork_thread(thread_id, request_of::<ForkHostThreadRequest>(body)).await?);
        }

        // §3.4's account switch. Not one of the commands below: the daemon owns the client-facing route and calls this with an identity it has
        // already resolved, so nothing here re-reads the accounts store.
        if rest == "/identity" && method == "POST" {
            let body = request_of::<SetThreadIdentityRequest>(read_json_body(request).await?);
            return send_json(response, 200, &orchestrator.set_identity(thread_id, body).await?);
        }

        // The daemon's timeline notice (a busy account switch that failed after the stop).
        if rest == "/notice" && method == "POST" {
            let body = request_of::<AppendThreadNoticeRequest>(read_json_body(request).await?);
            return send_json(response, 200, &orchestrator.append_notice(thread_id, body).await?);
        }

        if rest == "/thread" && method == "GET" {
            let after = parse_after(params)?;
            let read = ThreadReadOptions { window: parse_read_window(params), agent_rows: parse_agent_rows(params) };
            return send_json(response, 200, &orchestrator.read_thread(thread_id, after, read).await?);
        }

        // The thread's head (`thread_head_of`): the daemon's per-call and per-event readers' compact read.
        if rest == "/head" && method == "GET" {
            let query = thread_head_query_of(|name| params.get(name).map(str::to_owned));
            if let Some(problem) = thread_head_query_problem(&query) {
                return send_refusal(response, 400, AgentChatErrorCode::InvalidCommand, problem);
            }
            return send_json(response, 200, &orchestrator.read_thread_head(thread_id, query).await?);
        }

        // A page of turns older than the retained window (design 2026-09-23, C). `before` is opaque and passed through; the orchestrator decodes
        // it and treats a malformed one as a first-page request. 503 `INDEX_UNAVAILABLE` without a usable index.
        if rest == "/history" && method == "GET" {
            let query = ThreadHistoryQuery {
                before: non_empty_param(params, "before"),
                turns: Some(clamped_int_param(params, "turns", 1, THREAD_HISTORY_MAX_TURNS, THREAD_HISTORY_DEFAULT_TURNS)),
                window_cut: non_empty_param(params, "windowCut"),
            };
            return send_json(response, 200, &orchestrator.read_history(thread_id, query).await?);
        }

        // The thread's own prompts, newest first (the right rail's History), only once the index holds the thread's whole log. Otherwise 200
        // `indexed: false` (with `catchingUp: true` while a catch-up will close the gap: ask again shortly; without it when there is no usable
        // index or the thread will not be caught up before the host restarts) and the client lists the prompts it holds. A read that failed is a
        // 503 `INDEX_UNAVAILABLE`, retryable: never an answer the client would keep. `before` is opaque and passed through; the index reads a
        // malformed one as a first-page request. A page may hold fewer than `limit` prompts (none, even) with a `before` when its scan budget ran
        // out; `before` null alone says there is nothing older. The user messages a revert drops go by the fold's own rule, over the whole log
        // (the live fold counts its restoring pass over its retained window, and a log with no started turn, numbered by checkpoints, keeps none
        // of them here).
        if rest == "/prompts" && method == "GET" {
            let query = ThreadPromptsQuery {
                before: non_empty_param(params, "before"),
                limit: Some(clamped_int_param(params, "limit", 1, THREAD_PROMPTS_MAX_LIMIT, THREAD_PROMPTS_DEFAULT_LIMIT)),
            };
            return send_json(response, 200, &orchestrator.read_prompts(thread_id, query).await?);
        }

        // One prompt's whole text, for an entry the page cut. Its 404 is `PROMPT_NOT_FOUND`, never `THREAD_NOT_FOUND`: that is what a host
        // predating the route answers for it (the route miss below), and a reader must tell "no such prompt" from "no such route". It is answered
        // only when the index holds the whole thread; whenever the index cannot say (catching up, behind, a failed read, none usable), 503
        // `INDEX_UNAVAILABLE`.
        if method == "GET"
            && let Some(prompt) = rt::re!(r"^\/prompts\/([^/]+)$").exec(rest)
        {
            let message_id = decode_uri_component(prompt.str(1))?;
            let Some(body) = orchestrator.read_prompt_text(thread_id, &message_id).await? else {
                let message = format!("No prompt '{message_id}' in this thread: no such message, or not one the user sent.");
                return send_refusal(response, 404, AgentChatErrorCode::PromptNotFound, message);
            };
            return send_json(response, 200, &body);
        }

        // What the thread's live session loaded (an Agent Profile chat's composer catalog); `live: false` without one. Never starts a session.
        if rest == "/catalog" && method == "GET" {
            return send_json(response, 200, &orchestrator.read_catalog(thread_id).await?);
        }

        // On-demand agent rows: ONE frame of the agents' rows, written into the stream the body names, in order with its events, never on this
        // response, which would race the stream. Additive: a host that predates it answers its generic route-miss 404.
        if rest == "/agent-rows" && method == "POST" {
            let AgentRowsRequest { stream_id, agent_ids } = parse_agent_rows_request(&read_json_body(request).await?)?;
            let open = self.agent_row_streams.borrow().get(&stream_id).filter(|open| open.thread_id == thread_id).map(|open| open.stream.clone());
            return match open.map_or(AgentRowsOutcome::Closed, |stream| stream.request_agent_rows(&agent_ids)) {
                AgentRowsOutcome::Gone => Err(thread_not_found(thread_id).into()),
                AgentRowsOutcome::Closed => {
                    send_refusal(response, 404, AgentChatErrorCode::StreamNotFound, "That stream is no longer open; ask on the next one.")
                }
                AgentRowsOutcome::Ok => send_json(response, 200, &AgentRowsResponse { ok: true }),
            };
        }

        if rest == "/summary" && method == "GET" {
            if orchestrator.summary(thread_id).is_none() {
                // The thread exists but nothing is loaded yet: read it first.
                orchestrator.read_thread(thread_id, None, ThreadReadOptions::default()).await?;
            }
            // `pendingRequests` is always present, even for a thread that answered nothing: the daemon iterates it without a guard.
            return send_json(response, 200, &orchestrator.summary(thread_id).unwrap_or_default());
        }

        if method == "GET"
            && let Some(diff) = rt::re!(r"^\/turns\/(\d+)\/diff$").exec(rest)
        {
            let turn_count = num::parse_int(diff.str(1), 10);
            // Opt-in: absent (or anything but 1/true) shows every change.
            let ignore_whitespace = matches!(params.get("ignoreWhitespace"), Some("1" | "true"));
            let diff_options = TurnDiffOptions { ignore_whitespace: Some(ignore_whitespace) };
            let Some(body) = orchestrator.read_turn_diff(thread_id, turn_count as i64, diff_options).await? else {
                let message = format!("No checkpoint for turn {}.", num::to_string(turn_count));
                return send_refusal(response, 404, AgentChatErrorCode::ThreadNotFound, message);
            };
            return send_json(response, 200, &body);
        }

        if method == "GET"
            && let Some(item) = rt::re!(r"^\/items\/([^/]+)$").exec(rest)
        {
            let item_id = decode_uri_component(item.str(1))?;
            let Some(item) = orchestrator.read_item(thread_id, &item_id).await? else {
                return send_refusal(response, 404, AgentChatErrorCode::ThreadNotFound, format!("No item '{item_id}'."));
            };
            return send_json(response, 200, &ThreadItemResponse { item });
        }

        // The streamed output of the tool call the item belongs to, joined from the log: one window of it when `?offset=`/`?maxBytes=` ask for one
        // (from the store's cache: the log's tail, not the whole log, per page), else the whole join, exactly as before windows, for a daemon that
        // asks for none. Its 404 is `ITEM_NOT_FOUND`, never `THREAD_NOT_FOUND`: that is what a host predating this route answers for it (the route
        // miss below), and a reader must tell "no such item" from "no such route". A host that predates windows matches this route on the path
        // alone and answers the whole join whatever the query says; readers tell the two bodies apart.
        if method == "GET"
            && let Some(item) = rt::re!(r"^\/items\/([^/]+)\/output$").exec(rest)
        {
            let item_id = decode_uri_component(item.str(1))?;
            match parse_item_output_window(params)? {
                None => {
                    if let Some(body) = orchestrator.read_tool_output(thread_id, &item_id).await? {
                        return send_json(response, 200, &body);
                    }
                }
                Some(window) => {
                    if let Some(body) = orchestrator.read_tool_output_window(thread_id, &item_id, window).await? {
                        return send_json(response, 200, &body);
                    }
                }
            }
            let message = format!("No tool call behind item '{item_id}': no such item, or it is not a tool call.");
            return send_refusal(response, 404, AgentChatErrorCode::ItemNotFound, message);
        }

        if rest == "/attachments" && method == "POST" {
            return self.handle_attachment_upload(request, response, thread_id, params).await;
        }

        // One request of an MCP App (spec 2026-10-14 §3): the app is the one the body's `itemId` row carries, its server that row's own, the
        // request run through the thread's live provider session (`mcp_apps`). Additive: a host that predates it answers its generic route-miss 404.
        if method == "POST"
            && let Some(app) = rt::re!(r"^\/mcp-apps\/([^/]+)$").exec(rest)
        {
            let name = decode_uri_component(app.str(1))?;
            let Some(operation) = Some(name.as_str()).filter(|name| is_mcp_app_operation(name)).and_then(McpAppOperation::from_name) else {
                return Err(invalid_command(format!("Unknown MCP app request '{name}'.")).into());
            };
            let body = read_json_body(request).await?;
            return send_json(response, 200, &orchestrator.mcp_app_request(thread_id, operation, body).await?);
        }

        // Unified MCP §9.3: the daemon's new manifest for this thread. Applied in-session where the provider re-lists, else at the session's next
        // idle point; never a turn.
        if rest == "/session-tools/refresh"
            && method == "POST"
            && let Some(session_tools_refresh) = &options.session_tools_refresh
        {
            let Some(manifest) = parse_session_tools_manifest(&read_json_body(request).await?) else {
                return Err(invalid_command("manifest {tools, instructions, deny} is required.").into());
            };
            return send_json(response, 200, &session_tools_refresh(thread_id, SessionToolsRefreshRequest { manifest }).await?);
        }

        if method == "GET"
            && let Some(attachment) = rt::re!(r"^\/attachments\/([^/]+)$").exec(rest)
        {
            let attachment_id = decode_uri_component(attachment.str(1))?;
            return match options.store.resolve_attachment(thread_id, &attachment_id).await {
                Ok(path) => send_json(response, 200, &AttachmentPathResponse { path }),
                Err(_) => send_refusal(response, 404, AgentChatErrorCode::ThreadNotFound, format!("No attachment '{attachment_id}'.")),
            };
        }

        if method == "POST"
            && let Some(command) = rest.strip_prefix('/').and_then(AgentChatCommandName::from_name)
        {
            let body = read_json_body(request).await?;
            return send_json(response, 200, &orchestrator.command(thread_id, command, body).await?);
        }

        send_refusal(response, 404, AgentChatErrorCode::ThreadNotFound, format!("No route for {method} {path}."))
    }

    /// `GET /threads/:id/events`, behind the thread gate ([`Self::thread_route`]). Counted in flight only while it starts: an open stream never
    /// keeps a retiring host from releasing its thread; the release ends the stream instead ([`AgentHostServer::end_thread_streams`]).
    async fn serve_events(self: &Rc<Self>, response: &ServerResponse, params: &UrlSearchParams, thread_id: &str) -> Result<()> {
        let options = &self.options;
        let after = parse_after(params)?;
        let read_options = ThreadReadOptions { window: parse_read_window(params), agent_rows: parse_agent_rows(params) };
        let release_watcher = options.add_provider_watcher.as_ref().map(|add| add());
        // On-demand agent rows: the stream gets an id a `POST …/agent-rows` names, and its frame is built from the fold in the step that writes it
        // (`stream`).
        let stream_id = read_options.agent_rows.map(|_| crypto::random_uuid());
        let key = self.next_stream.get();
        self.next_stream.set(key + 1);

        let (subscribing, subscribed) = (options.orchestrator.clone(), thread_id.to_owned());
        let (reading, read_id) = (options.orchestrator.clone(), thread_id.to_owned());
        let (closing, closed_id) = (self.clone(), stream_id.clone());
        let stream = create_thread_stream(ThreadStreamOptions {
            response: Rc::new(response.clone()),
            host_instance_id: options.host_instance_id.clone(),
            subscribe: Rc::new(move |on_events, on_history_import| {
                Box::pin(subscribing.subscribe(&subscribed, ThreadSubscription { on_events, on_history_import: Some(on_history_import) }))
            }),
            agent_rows: stream_id.clone().map(|stream_id| {
                let (orchestrator, thread_id) = (options.orchestrator.clone(), thread_id.to_owned());
                ThreadStreamAgentRows { stream_id, frame: Rc::new(move |agent_ids| orchestrator.agent_rows_frame(&thread_id, agent_ids)) }
            }),
            read: Rc::new(move || {
                // Only for a client that asked: an older one expects the whole window ([`ThreadReadWindow`]) and every agent's rows.
                let read = reading.read_thread(&read_id, after, read_options);
                Box::pin(async move {
                    Ok(match read.await? {
                        ThreadReadResponse::Snapshot { thread } => vec![AgentChatStreamFrame::Snapshot { thread }],
                        ThreadReadResponse::Events { events, .. } => {
                            events.into_iter().map(|event| AgentChatStreamFrame::Event { seq: event.seq, event }).collect()
                        }
                    })
                })
            }),
            on_close: Some(Rc::new(move |_| {
                closing.streams.borrow_mut().shift_remove(&key);
                if let Some(stream_id) = &closed_id {
                    closing.agent_row_streams.borrow_mut().shift_remove(stream_id);
                }
                if let Some(release) = &release_watcher {
                    release.off();
                }
            })),
        });
        let open = || OpenStream { thread_id: thread_id.to_owned(), stream: stream.clone() };
        self.streams.borrow_mut().insert(key, open());
        if let Some(stream_id) = stream_id {
            self.agent_row_streams.borrow_mut().insert(stream_id, open());
        }
        stream.start().await
    }
}

/// What [`ServerState::route`] knows of a thread-scoped request.
struct ThreadRequest<'a> {
    method: &'a str,
    path: &'a str,
    params: &'a UrlSearchParams,
    thread_id: &'a str,
    /// The path after the thread's id: empty, or from its `/` on.
    rest: &'a str,
}

#[cfg(test)]
#[path = "http_server_test.rs"]
mod http_server_test;
