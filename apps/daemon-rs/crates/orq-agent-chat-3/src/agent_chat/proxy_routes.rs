//! Port of apps/daemon/src/agent-chat/proxy-routes.ts
//!
//! The daemon half of §6.2 and §6.3: every chat route, proxied onto the agent host's unix socket.
//!
//! The daemon is a **proxy, not a translator**: a command body crosses unchanged and the host's error envelope is passed through verbatim, so
//! there is exactly one place that decides what `COMMAND_REJECTED` means.
//!
//! Registered on BOTH transports, inheriting their auth unchanged (§6): bearer on HTTP, none on the unix socket. The chat stream does **not**
//! get the `?token=` carve-out `/ws` and `/api/fs/download` have: nothing here is fetched by a bare browser navigation.
use super::busy_switch::CommandRefusal;
use super::ndjson_forward::{DAEMON_STREAM_HEARTBEAT_MS, NdjsonForwarder, accepts_gzip, create_streaming_gzip};
use super::provider_auth_overlay::overlay_managed_account_auth;
use super::visual_urls::{VISUAL_PAGE_HEADERS, VisualUrlSigner};
use fastify::{Fastify, Payload, Query, Reply, Request};
use orq_agent_chat_1::agent_chat::delegates::DelegateStopCommand;
use orq_agent_chat_2::agent_chat::host_client::{HostClient, HostJsonInit, HostJsonResponse, HostOpenInit, HostUnavailableError};
use orq_agent_host_index_1::agent_host::server::extra_routes::agent_host_extra_routes;
use orq_agent_host_support_1::agent_host::host_protocol::agent_host_routes;
use orq_api_5::api_pkg::{AgentAccountsResponse, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AGENT_CHAT_COMMAND_NAMES, AGENT_ROWS_QUERY_PARAM, AccountCommandBody, AgentChatCommandName, AgentChatErrorCode, AgentChatErrorEnvelope,
    AgentHostStatusResponse, CommandReceiptResponse, McpAppOperation, Skill, SlashCommand, THREAD_SEARCH_MAX_QUERY_CHARS, ThreadCatalogResponse,
    ThreadCatalogSource, ThreadSearchResponse, ThreadSnapshotPayload, agent_chat_command_path, agent_chat_routes, agent_rows_mode_of,
    is_html_render_attachment_id, thread_head_of, thread_head_query_of, thread_head_query_params, thread_head_query_problem,
};
use rt::abort::AbortController;
use rt::console::Logger;
use rt::fs::{self, ReadStreamOptions};
use rt::http::HeaderValue;
use rt::time::set_interval;
use rt::url::UrlSearchParams;
use rt::{Error, LocalBoxFuture, Result, json, num, str16, uri};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::sync::LazyLock;

/// Maps a §6.2 command name onto the host's route for the same command.
fn host_command_route(name: AgentChatCommandName, thread_id: &str) -> String {
    match name {
        AgentChatCommandName::Turn => agent_host_routes::turn(thread_id),
        AgentChatCommandName::Interrupt => agent_host_routes::interrupt(thread_id),
        AgentChatCommandName::Approval => agent_host_routes::approval(thread_id),
        AgentChatCommandName::Answer => agent_host_routes::answer(thread_id),
        AgentChatCommandName::Dismiss => agent_host_routes::dismiss(thread_id),
        AgentChatCommandName::Revert => agent_host_routes::revert(thread_id),
        AgentChatCommandName::Compact => agent_host_routes::compact(thread_id),
        AgentChatCommandName::Mode => agent_host_routes::mode(thread_id),
        AgentChatCommandName::Background => agent_host_routes::background(thread_id),
        AgentChatCommandName::TaskStop => agent_host_routes::task_stop(thread_id),
        AgentChatCommandName::SessionStop => agent_host_routes::session_stop(thread_id),
    }
}

/// What [`AgentChatRouteDeps::switch_profile`] is given.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SwitchProfileInput {
    pub command_id: String,
    /// As the body carried it, validated by the service: an id, or `null` for Global; anything else (`None`: absent) is INVALID_COMMAND.
    pub profile_id: Option<Value>,
}

/// What [`AgentChatRouteDeps::profile_catalog`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProfileCatalog {
    pub slash_commands: Vec<SlashCommand>,
    pub skills: Vec<Skill>,
}

/// What [`AgentChatRouteDeps::restart_host`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RestartHostResult {
    /// The new instance id; `None` when the replacement never became ready (§8's "reported as not switched").
    pub host_instance_id: Option<String>,
    /// The threads that were marked.
    pub marked_thread_ids: Vec<String>,
}

/// What the routes need. An `Option` is what TS leaves optional: route tests build partial deps.
#[derive(Clone)]
pub struct AgentChatRouteDeps {
    /// The routing client in the daemon: each request reaches the host that serves it.
    pub client: Rc<dyn HostClient>,
    /// False while the host is restarting/foreign → every route answers 503.
    pub is_host_healthy: Rc<dyn Fn() -> bool>,
    /// The tab, or `None` when this id is not a chat session.
    pub chat_session: Rc<dyn Fn(&str) -> Option<SessionSummary>>,
    /// The adopted host's instance id (`AgentHostHealthResponse.host_instance_id`), `None` when none. Keys what this daemon learned about that
    /// host's routes (the head route's miss): a restart or a handover brings another id, and the host is asked afresh. Absent: nothing is
    /// remembered.
    pub host_instance_id: Option<Rc<dyn Fn() -> Option<String>>>,
    /// Remember the sequence a client has been served to (§5.2 `lastSeq`).
    pub note_seq: Rc<dyn Fn(&str, i64)>,
    /// boxes: why a command that runs the agent CLI (a turn, a compaction) cannot run in this chat now (its project's box was destroyed), or
    /// `None`.
    pub agent_run_refusal: Option<Rc<dyn Fn(&str) -> Option<String>>>,
    /// §3.4's account switch. **Not** a proxied command: the body is not forwarded verbatim. The daemon resolves the account, recomposes the
    /// launch environment, prepares the home and only then calls the host. An error's `code` is mapped onto the §6.2 list.
    pub switch_account: Rc<dyn Fn(String, AccountCommandBody) -> LocalBoxFuture<'static, Result<CommandReceiptResponse>>>,
    /// Why this chat refuses a command right now, or `None`: a busy account switch in flight fences the chat (`busy_switch.rs`): `turn`,
    /// `answer`, `compact` and `revert` are refused, whoever sends them, but the switch's own continue turn. Every sender (GUI, MCP, workflows,
    /// scheduled prompts, limit recovery, deliveries) reaches the host through these routes.
    pub command_refusal: Option<Rc<dyn Fn(&str, AgentChatCommandName, &Value) -> Option<CommandRefusal>>>,
    /// The Agent Profile switch (spec 2026-10-18 §5.3), daemon-owned like `switch_account`: only the daemon resolves the profile's prepared
    /// directory and recomposes the launch. Without it the route 404s.
    pub switch_profile: Option<Rc<dyn Fn(String, SwitchProfileInput) -> LocalBoxFuture<'static, Result<CommandReceiptResponse>>>>,
    /// A profile chat's composer catalog when its live session reported none: the profile's own items (`AgentChatService::profile_catalog`);
    /// `None` when there is none to offer. Without it the catalog is empty.
    pub profile_catalog: Option<Rc<dyn Fn(SessionSummary) -> LocalBoxFuture<'static, Result<Option<ProfileCatalog>>>>>,
    /// §6.3 `POST /api/agent-host/stop`: the host writes every continuation marker for a running thread with a usable cursor, then drains and
    /// stops, and the supervisor brings a replacement up.
    pub restart_host: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<RestartHostResult>>>,
    /// `GET /api/agent-host/status`: the supervised host and a pending drain-restart's blockers, per thread
    /// (`AgentHostSupervisor::restart_status`). Without it the route answers 404.
    pub host_status: Option<Rc<dyn Fn() -> AgentHostStatusResponse>>,
    /// §6.3/§6.4, with the adapter id: a refresh that actually changed something raises the coarse `agent.providers.changed` and the client
    /// re-reads. Only `changed: true` broadcasts: a no-op refresh must not wake every client.
    pub on_providers_changed: Rc<dyn Fn(&str)>,
    /// The managed accounts, for the §7.7 auth overlay on every provider snapshot that leaves the daemon: a probe run under the host identity
    /// must not report "sign in again" while a managed account of that family is valid.
    pub managed_accounts: Option<Rc<dyn Fn() -> AgentAccountsResponse>>,
    /// `(session_id, attachment_id)`. §6.3 read-back: the host resolves an attachment id to an absolute path.
    pub attachment_path: Rc<dyn Fn(String, String) -> LocalBoxFuture<'static, Result<Option<String>>>>,
    /// Stream the file at this path to the client (`index.ts` owns the download headers).
    pub send_attachment: Rc<dyn Fn(Reply, String) -> LocalBoxFuture<'static, Result<Payload>>>,
    /// Mints and checks the signed URLs agent pages are framed from (spec 2026-10-14 §2.2).
    pub visual_urls: Rc<dyn VisualUrlSigner>,
    /// `(id, command, body)`: the host accepted an `interrupt` or a `session/stop` for this chat (any caller): the delegate stop cascade
    /// interrupts the chats it delegated to (`DelegateStopCascade::command_accepted`). Must not block. Without it nothing cascades.
    pub on_stop_command: Option<Rc<dyn Fn(&str, DelegateStopCommand, &Value)>>,
    /// `(id, command, body)`: an `interrupt` or `session/stop` for this chat is about to be forwarded: replies stop flowing to it until the
    /// returned callback runs (after the host answered and `on_stop_command` ran), so a turn the stop settles is not woken first
    /// (`DelegateStopCascade::command_requested`). Must not block.
    pub before_stop_command: Option<Rc<dyn Fn(&str, DelegateStopCommand, &Value) -> Rc<dyn Fn()>>>,
    /// `warn` and `error` are used; silent when `None`.
    pub logger: Option<Rc<dyn Logger>>,
}

/// How long an MCP App's request may wait on the host: the host bounds the provider call itself at two minutes; this lets that answer through.
const MCP_APP_PROXY_TIMEOUT_MS: i64 = 130_000;

/// The §6.2 status of every code. Total by construction: a code added to [`AgentChatErrorCode`] without a status here does not compile.
/// `limit_recovery_routes.rs`, `lineage_routes.rs` and `scheduled_prompt_routes.rs` answer by it too.
pub fn chat_error_status(code: AgentChatErrorCode) -> i64 {
    match code {
        AgentChatErrorCode::InvalidCommand => 400,
        AgentChatErrorCode::ThreadNotFound | AgentChatErrorCode::ItemNotFound | AgentChatErrorCode::PromptNotFound | AgentChatErrorCode::StreamNotFound => {
            404
        }
        AgentChatErrorCode::CommandIdConflict
        | AgentChatErrorCode::CommandRejected
        | AgentChatErrorCode::CompactionUnavailable
        | AgentChatErrorCode::TurnNotIdle
        | AgentChatErrorCode::ThreadNotOwned
        | AgentChatErrorCode::HostRetiring => 409,
        AgentChatErrorCode::HostUnavailable | AgentChatErrorCode::IndexUnavailable => 503,
    }
}

/// Build a Fastify path pattern from the shared route builders, so the daemon and the client can never drift on a path. The builders
/// percent-encode their arguments (correct for a real id), which turns `:id` into `%3Aid`; decode it back so Fastify sees a parameter.
pub fn pattern(path: &str) -> String {
    uri::decode_uri_component(path).unwrap_or_else(|_| path.to_owned())
}

/// `agent_chat_routes::turn_diff` takes a number, so the pattern is built from a placeholder count and the digits swapped for the parameter,
/// keeping the shape (`/turns/<n>/diff`) owned by the one shared builder.
static TURN_DIFF_PATTERN: LazyLock<String> = LazyLock::new(|| {
    let path = pattern(&agent_chat_routes::turn_diff(":id", 0));
    path.strip_suffix("/0/diff").map_or_else(|| path.clone(), |turns| format!("{turns}/:turnCount/diff"))
});

/// The signed page route's pattern. The daemon's bearer hook lets exactly this route through (`index.ts`): an iframe cannot send the header,
/// and the route refuses anything its signature does not authorise.
pub static AGENT_VISUAL_ROUTE_PATTERN: LazyLock<String> = LazyLock::new(|| pattern(&agent_chat_routes::visual(":id", ":attachmentId")));

/// A refusal a frame may display: plain text, under the page's own sandbox.
fn refuse_visual(reply: &Reply, status: i64, message: &str) -> Result<Payload> {
    let csp = VISUAL_PAGE_HEADERS.iter().find(|(name, _)| *name == "Content-Security-Policy").map_or("", |(_, value)| *value);
    reply
        .code(status)
        .header("Content-Type", "text/plain; charset=utf-8")
        .header("Content-Security-Policy", csp)
        .header("X-Content-Type-Options", "nosniff")
        .header("Cache-Control", "private, no-store")
        .send(message)
}

type Deps = Rc<AgentChatRouteDeps>;

/// A handler with the routes' deps bound.
fn on<F, Fut>(deps: &Deps, run: F) -> impl Fn(Request, Reply) -> Fut + 'static
where
    F: Fn(Deps, Request, Reply) -> Fut + 'static,
    Fut: Future<Output = Result<Payload>> + 'static,
{
    let deps = deps.clone();
    move |request, reply| run(deps.clone(), request, reply)
}

/// Register every §6.2/§6.3 route on both transports. Chat commands do not change daemon security settings, unlike `PUT /api/config/daemon`.
pub fn register_agent_chat_routes(app: &Fastify, deps: AgentChatRouteDeps) {
    let deps = &Rc::new(deps);
    // --- §6.2 commands ---
    for &name in AGENT_CHAT_COMMAND_NAMES {
        app.post(&pattern(&agent_chat_command_path(":id", name)), on(deps, move |deps, request, reply| command(deps, name, request, reply)));
    }

    // --- §3.4 the account switch (daemon-owned, not a proxied command) ---
    app.post(&pattern(&agent_chat_routes::account(":id")), on(deps, switch_account));

    // --- Agent Profiles: the profile switch (daemon-owned, as the account's) ---
    if let Some(switch) = &deps.switch_profile {
        let switch = switch.clone();
        app.post(
            &pattern(&agent_chat_routes::profile(":id")),
            on(deps, move |deps, request, reply| switch_profile(deps, switch.clone(), request, reply)),
        );
    }

    // --- §6.3 reads ---

    // `?agentRows=on-demand` (`AGENT_ROWS_QUERY_PARAM`) passes through to the host on both reads, beside `window`: a host that knows it leaves
    // the settled agents' on-demand rows out of a snapshot, one that predates it ignores it. Only the one value: anything else is no opt-in.
    app.get(&pattern(&agent_chat_routes::thread(":id")), on(deps, read_thread));

    // The thread's head (`thread_head.rs`): the daemon's per-call and per-event readers (the MCP's waits and status reads, the reply router,
    // the delivery queue, session-tool callers) ask for this instead of a whole snapshot. A host that predates its `/head` route answers the
    // route miss; the head is then derived here from that host's snapshot by the same `thread_head_of`, so the answer is the same either way,
    // and that host instance is not asked again: the decision is kept per host instance, so a handover's new host is asked afresh.
    let head_route_missing_on = Rc::new(RefCell::new(None::<String>));
    app.get(
        &pattern(&agent_chat_routes::thread_head(":id")),
        on(deps, move |deps, request, reply| thread_head(deps, head_route_missing_on.clone(), request, reply)),
    );

    app.get(
        &pattern(&agent_chat_routes::item(":id", ":itemId")),
        on(deps, |deps, request, reply| async move {
            let (id, item_id) = (request.param("id"), request.param("itemId"));
            if let Some(refused) = refuse(&deps, &reply, id) {
                return refused;
            }
            forward(&deps, &reply, "GET", &agent_host_routes::item(id, item_id), None).await
        }),
    );

    // The streamed output of the tool call an item belongs to, joined by the host from the log: one window of it when `?offset=`/`?maxBytes=`
    // ask for one, forwarded verbatim and never interpreted. The host owns their rules (`parse_item_output_window`), so an empty or a repeated
    // value crosses as it came and gets the host's own answer (a 400 for `?offset=`); dropping it here turned `?offset=` into the whole join
    // and `?offset=1&offset=2` into a window from 0. Passed through verbatim, 404s included: the host's own is `ITEM_NOT_FOUND`, and a
    // surviving older host's route miss is its generic `THREAD_NOT_FOUND`, so a caller can tell them apart (the MCP's `read_tool_output` takes
    // either as "no streamed output" and answers the item's own text). Unlike `/search`, nothing is synthesised here: no answer of this route
    // could stand for an older host's, and a host that predates windows answers the whole join, which the reader tells apart itself.
    app.get(
        &pattern(&agent_chat_routes::item_output(":id", ":itemId")),
        on(deps, |deps, request, reply| async move {
            let (id, item_id) = (request.param("id"), request.param("itemId"));
            if let Some(refused) = refuse(&deps, &reply, id) {
                return refused;
            }
            let path = format!("{}{}", agent_host_routes::item_output(id, item_id), verbatim_query(&request.query(), &["offset", "maxBytes"]));
            forward(&deps, &reply, "GET", &path, None).await
        }),
    );

    app.get(
        &TURN_DIFF_PATTERN,
        on(deps, |deps, request, reply| async move {
            let id = request.param("id");
            if let Some(refused) = refuse(&deps, &reply, id) {
                return refused;
            }
            let turn_count = num::number(request.param("turnCount"));
            if turn_count.fract() != 0.0 || !turn_count.is_finite() || turn_count < 0.0 {
                return refuse_with(&reply, 400, AgentChatErrorCode::InvalidCommand, "turn count must be a non-negative integer.");
            }
            let path = with_query(&agent_host_routes::turn_diff(id, turn_count as i64), &[("ignoreWhitespace", asked(&request, "ignoreWhitespace"))]);
            forward(&deps, &reply, "GET", &path, None).await
        }),
    );

    // A page of turns older than the client's window (design 2026-09-23 "thread index and lazy boot"). Forwarded, never interpreted: the host
    // owns the cursor format and the `turns` clamp, and a host without a usable index answers 503 `INDEX_UNAVAILABLE` itself. The page's `seq`
    // is deliberately NOT noted: it names the thread's current sequence while the page carries only old turns, so moving the tab's reconnect
    // cursor to it would let a §6.3 reconnect skip live events the client was never sent.
    app.get(
        &pattern(&agent_chat_routes::history(":id")),
        on(deps, |deps, request, reply| async move {
            let id = request.param("id");
            if let Some(refused) = refuse(&deps, &reply, id) {
                return refused;
            }
            let query = ["before", "turns", "windowCut"].map(|name| (name, asked(&request, name)));
            forward(&deps, &reply, "GET", &with_query(&agent_host_routes::history(id), &query), None).await
        }),
    );

    // The thread's own prompts, newest first, from the host's index (the right rail's History), and one prompt's whole text. Forwarded, never
    // interpreted, like history: the host owns the cursor and the `limit` clamp, and answers itself for an index that cannot list the thread
    // whole (200 `indexed:false`, with `catchingUp` while it catches up) or failed a read (503 `INDEX_UNAVAILABLE`), both passed through
    // verbatim. Every 404 passes through untouched: the host's own `PROMPT_NOT_FOUND`, and a surviving older host's generic route-miss
    // `THREAD_NOT_FOUND`, which the client takes as "fall back to what you hold". Unlike `/search`, nothing is synthesised for that miss: on a
    // per-thread route a 404 can also mean the thread is gone.
    app.get(
        &pattern(&agent_chat_routes::prompts(":id")),
        on(deps, |deps, request, reply| async move {
            let id = request.param("id");
            if let Some(refused) = refuse(&deps, &reply, id) {
                return refused;
            }
            let query = ["before", "limit"].map(|name| (name, asked(&request, name)));
            forward(&deps, &reply, "GET", &with_query(&agent_host_routes::prompts(id), &query), None).await
        }),
    );

    app.get(
        &pattern(&agent_chat_routes::prompt_text(":id", ":messageId")),
        on(deps, |deps, request, reply| async move {
            let (id, message_id) = (request.param("id"), request.param("messageId"));
            if let Some(refused) = refuse(&deps, &reply, id) {
                return refused;
            }
            forward(&deps, &reply, "GET", &agent_host_routes::prompt_text(id, message_id), None).await
        }),
    );

    // An Agent Profile chat's composer catalog (`ThreadCatalogResponse`): what its live session loaded (the host's `/catalog`), else the
    // profile's own items, never the provider's Global catalog. A Global chat answers `none` without asking the host (its composer is
    // unchanged); ONLY a Global chat does. A host that cannot answer (unhealthy, an older host's route miss, a failure) is "no live report",
    // never an error: the fallback still answers. A profile catalog that cannot be offered (gone, unreadable, a failure) is the profile's,
    // empty.
    app.get(&pattern(&agent_chat_routes::catalog(":id")), on(deps, catalog));

    // The long-lived §6.3 subscription. Hijacked so Fastify's serializer never sees it: the response is raw chunked NDJSON, piped from the host
    // with backpressure, and the upstream is cancelled the moment the client goes.
    app.get(
        &pattern(&agent_chat_routes::events(":id")),
        on(deps, |deps, request, reply| async move {
            let id = request.param("id");
            if let Some(refused) = refuse(&deps, &reply, id) {
                return refused;
            }
            let path = with_query(&agent_host_routes::events(id), &read_window(&request));
            pipe_stream(&deps, &request, &reply, &path).await
        }),
    );

    // On-demand agent rows: the host writes the rows into the stream the body names (the client's own, through this daemon's pipe, in order
    // with its events) and answers only that it did. Forwarded as it is; the host validates it, and an older host answers its route miss.
    app.post(
        &pattern(&agent_chat_routes::agent_rows(":id")),
        on(deps, |deps, request, reply| async move {
            let id = request.param("id");
            if let Some(refused) = refuse(&deps, &reply, id) {
                return refused;
            }
            forward(&deps, &reply, "POST", &agent_host_routes::agent_rows(id), Some(body_of(&request))).await
        }),
    );

    // --- §6.3 host-level ---

    app.get(
        agent_chat_routes::PROVIDERS,
        on(deps, |deps, _request, reply| async move {
            if !(deps.is_host_healthy)() {
                return host_unavailable(&reply);
            }
            let mut answer = forward_json(&deps, &reply, "GET", agent_host_routes::PROVIDERS, None, ForwardOptions::default()).await?;
            if let Forwarded::Value(Value::Object(value)) = &mut answer
                && let Some(Value::Array(providers)) = value.get_mut("providers")
            {
                for provider in providers {
                    overlay_auth(&deps, provider);
                }
            }
            Ok(answer.into())
        }),
    );

    // Full-text search across every thread the host has indexed (design 2026-09-23). Host-level like `providers`, so no tab gate. `q` crosses
    // untouched: quoting it for the FTS parser and clamping `q`/`limit` happen once, on the host. "No index" is never an error on this route: a
    // current host without a usable one answers 200 `indexed:false` itself, passed through, and the one case the daemon has to speak for is the
    // 404 below.
    app.get(
        agent_chat_routes::SEARCH,
        on(deps, |deps, request, reply| async move {
            if !(deps.is_host_healthy)() {
                return host_unavailable(&reply);
            }
            let query = ["q", "limit", "projectPath"].map(|name| (name, asked(&request, name)));
            // The one 404 this route can see: a surviving older host predates `/search` and answers its generic route-miss 404 until its
            // drain-restart (a current host never 404s here). That means exactly "no index on this host", so answer the shape the palette
            // renders as unavailable rather than an error. `…/history` keeps its passthrough: there a 404 can also mean the thread is gone.
            let q = request.query_str("q");
            let not_found = || json::to_value(&unindexed_search(q.as_deref()));
            let options = ForwardOptions { not_found: Some(&not_found), ..Default::default() };
            Ok(forward_json(&deps, &reply, "GET", &with_query(agent_host_routes::SEARCH, &query), None, options).await?.into())
        }),
    );

    app.post(
        &pattern(&agent_chat_routes::provider_refresh(":id")),
        on(deps, |deps, request, reply| async move {
            if !(deps.is_host_healthy)() {
                return host_unavailable(&reply);
            }
            let id = request.param("id");
            let path = agent_host_routes::provider_refresh(id);
            let mut answer = forward_json(&deps, &reply, "POST", &path, Some(body_of(&request)), ForwardOptions::default()).await?;
            if let Forwarded::Value(Value::Object(value)) = &mut answer {
                if value.get("changed") == Some(&Value::Bool(true)) {
                    (deps.on_providers_changed)(id);
                }
                if let Some(provider @ Value::Object(_)) = value.get_mut("provider") {
                    overlay_auth(&deps, provider);
                }
            }
            Ok(answer.into())
        }),
    );

    // §6.3 attachment read-back. `/api/fs/download` cannot serve these: it is confined to `fsRoot` and the thread's attachments live under the
    // appdir's `daemon/agent/threads/<id>/attachments`. The host resolves the id (it owns the namespace and its traversal guard) and the daemon
    // streams the file, carrying the same `?token=` carve-out a native `<a download>` needs.
    app.get(
        &pattern(&agent_chat_routes::attachment(":id", ":attachmentId")),
        on(deps, |deps, request, reply| async move {
            let (id, attachment_id) = (request.param("id"), request.param("attachmentId"));
            if let Some(refused) = refuse(&deps, &reply, id) {
                return refused;
            }
            let path = match (deps.attachment_path)(id.to_owned(), attachment_id.to_owned()).await {
                Ok(path) => path,
                Err(error) => {
                    if !error.is::<HostUnavailableError>() {
                        deps.error(&format!("agent chat attachment resolve failed {error:?}"));
                    }
                    return host_unavailable(&reply);
                }
            };
            match path.filter(|path| !path.is_empty()) {
                Some(path) => (deps.send_attachment)(reply, path).await,
                None => refuse_with(&reply, 404, AgentChatErrorCode::ThreadNotFound, "No such attachment."),
            }
        }),
    );

    // Agent pages (spec 2026-10-14 §2.2). The mint is an ordinary authenticated chat route; it checks the id names a published page and nothing
    // else: the host's resolve on the signed read is what binds the id to its thread.
    app.post(
        &pattern(&agent_chat_routes::visual_url(":id", ":attachmentId")),
        on(deps, |deps, request, reply| async move {
            let (id, attachment_id) = (request.param("id"), request.param("attachmentId"));
            if (deps.chat_session)(id).is_none() {
                return thread_not_found(&reply);
            }
            if !is_html_render_attachment_id(attachment_id) {
                return refuse_with(&reply, 404, AgentChatErrorCode::ThreadNotFound, "No such page.");
            }
            Ok(Payload::json(&deps.visual_urls.mint(id, attachment_id)))
        }),
    );

    // The page itself, for an iframe: authorised by its signature alone, never by the bearer (which the frame cannot send), and served under
    // the sandbox CSP so it runs with an opaque origin.
    app.get(&AGENT_VISUAL_ROUTE_PATTERN, on(deps, visual_page));

    // MCP Apps (spec 2026-10-14 §3): one request of the app a completed tool row carries. Forwarded with the row's id in the body; the host
    // resolves the app from the stored row and runs the request through the thread's live provider session: the daemon never reaches the MCP
    // server itself. A tool call may take as long as the tool does, so the wait outlasts the host's own two-minute bound on it.
    let mcp_app_pattern = pattern(&agent_chat_routes::mcp_app(":id", ":itemId", McpAppOperation::ToolInfo));
    app.post(
        &mcp_app_pattern.replace(McpAppOperation::ToolInfo.as_str(), ":operation"),
        on(deps, |deps, request, reply| async move {
            let (id, item_id, operation) = (request.param("id"), request.param("itemId"), request.param("operation"));
            if (deps.chat_session)(id).is_none() {
                return thread_not_found(&reply);
            }
            let Some(operation) = McpAppOperation::from_name(operation) else {
                return refuse_with(&reply, 404, AgentChatErrorCode::ItemNotFound, "No such MCP app request.");
            };
            if !(deps.is_host_healthy)() {
                return host_unavailable(&reply);
            }
            let mut body = match request.body_value() {
                Some(Value::Object(body)) => body,
                _ => Map::new(),
            };
            body.insert("itemId".into(), item_id.into());
            let options = ForwardOptions { timeout_ms: Some(MCP_APP_PROXY_TIMEOUT_MS), ..Default::default() };
            let path = agent_host_extra_routes::mcp_app(id, operation);
            Ok(forward_json(&deps, &reply, "POST", &path, Some(body.into()), options).await?.into())
        }),
    );

    // What a deploy's pending restart waits on: Settings → System shows it, with a Stop for each task and the restart-now below. Read-only and
    // cheap: it answers from the supervisor's last fresh probe.
    app.get(
        agent_chat_routes::HOST_STATUS,
        on(deps, |deps, _request, reply| async move {
            match &deps.host_status {
                Some(host_status) => Ok(Payload::json(&host_status())),
                None => reply.code(404).send(serde_json::json!({ "error": { "code": "NOT_FOUND", "message": "Not found." } })),
            }
        }),
    );

    // The intentional host stop of §3.3/§6.3: the host writes every continuation marker for a running thread with a usable cursor, then drains
    // and stops. The supervisor then brings a replacement up and holds §8's deadline on it.
    app.post(
        agent_chat_routes::HOST_STOP,
        on(deps, |deps, _request, reply| async move {
            if !(deps.is_host_healthy)() {
                return host_unavailable(&reply);
            }
            match (deps.restart_host)().await {
                Ok(RestartHostResult { host_instance_id, marked_thread_ids }) => Ok(serde_json::json!({
                    "ok": host_instance_id.is_some(),
                    "markedThreadIds": marked_thread_ids,
                    "hostInstanceId": host_instance_id,
                })
                .into()),
                Err(error) => {
                    deps.error(&format!("agent host stop failed {error:?}"));
                    host_unavailable(&reply)
                }
            }
        }),
    );
}

// --- the handlers with more than a hop ---

async fn command(deps: Deps, name: AgentChatCommandName, request: Request, reply: Reply) -> Result<Payload> {
    let id = request.param("id");
    if let Some(refused) = refuse(&deps, &reply, id) {
        return refused;
    }
    let body = body_of(&request);
    // Spec 2026-11-14 §3: a busy account switch in flight takes no other agent work.
    if let Some(fenced) = deps.command_refusal.as_ref().and_then(|refusal| refusal(id, name, &body)) {
        return refuse_with(&reply, chat_error_status(fenced.code), fenced.code, &fenced.message);
    }
    // boxes: a turn in a chat whose box is gone would wait for a CLI that can never start.
    let runs_agent = matches!(name, AgentChatCommandName::Turn | AgentChatCommandName::Compact);
    if let Some(refusal) = deps.agent_run_refusal.as_ref().filter(|_| runs_agent).and_then(|refusal| refusal(id)) {
        let code = AgentChatErrorCode::CommandRejected;
        return refuse_with(&reply, chat_error_status(code), code, &refusal);
    }
    let stop = match name {
        AgentChatCommandName::Interrupt => Some(DelegateStopCommand::Interrupt),
        AgentChatCommandName::SessionStop => Some(DelegateStopCommand::SessionStop),
        _ => None,
    };
    // TS wraps both callbacks in a `try` that logs what they throw: these cannot fail.
    let stop_done = stop.and_then(|stop| deps.before_stop_command.as_ref().map(|before| before(id, stop, &body)));
    let answer = forward(&deps, &reply, "POST", &host_command_route(name, id), Some(body.clone())).await;
    // A stop the host took: the chats this one delegated stop too (`delegates.rs`).
    if let Some(stop) = stop
        && answer.is_ok()
        && reply.status_code() < 400
        && let Some(on_stop) = &deps.on_stop_command
    {
        on_stop(id, stop, &body);
    }
    if let Some(done) = stop_done {
        done();
    }
    answer
}

/// `String(body[name] ?? "")`.
fn body_string(body: &Value, name: &str) -> String {
    body.get(name).filter(|value| !value.is_null()).map(json::string).unwrap_or_default()
}

/// Map a `ChatSessionError`/host envelope code onto the closed §6.2 list. A daemon-side refusal that names no code is a 409
/// `COMMAND_REJECTED`, the same shape the client's command-rejection banner already understands.
fn refuse_switch(reply: &Reply, error: &Error) -> Result<Payload> {
    let code = error.code().and_then(|code| AgentChatErrorCode::from_name(&code)).unwrap_or(AgentChatErrorCode::CommandRejected);
    refuse_with(reply, chat_error_status(code), code, &error.message())
}

async fn switch_account(deps: Deps, request: Request, reply: Reply) -> Result<Payload> {
    let id = request.param("id");
    if let Some(refused) = refuse(&deps, &reply, id) {
        return refused;
    }
    let body = body_of(&request);
    let input = AccountCommandBody {
        command_id: body_string(&body, "commandId"),
        account_id: body_string(&body, "accountId"),
        // The user's own confirmation of the busy-switch modal: valid on both transports.
        while_busy: body.get("whileBusy") == Some(&Value::Bool(true)),
    };
    match (deps.switch_account)(id.to_owned(), input).await {
        Ok(receipt) => Ok(Payload::json(&receipt)),
        Err(error) => refuse_switch(&reply, &error),
    }
}

type SwitchProfile = Rc<dyn Fn(String, SwitchProfileInput) -> LocalBoxFuture<'static, Result<CommandReceiptResponse>>>;

async fn switch_profile(deps: Deps, switch: SwitchProfile, request: Request, reply: Reply) -> Result<Payload> {
    let id = request.param("id");
    if let Some(refused) = refuse(&deps, &reply, id) {
        return refused;
    }
    let body = body_of(&request);
    // `profile_id` is validated by the service: an id, or null for Global; anything else is INVALID_COMMAND.
    let input = SwitchProfileInput { command_id: body_string(&body, "commandId"), profile_id: body.get("profileId").cloned() };
    match switch(id.to_owned(), input).await {
        Ok(receipt) => Ok(Payload::json(&receipt)),
        // A profile refusal (PROFILE_NOT_READY, …) is a COMMAND_REJECTED with its reason.
        Err(error) => refuse_switch(&reply, &error),
    }
}

async fn read_thread(deps: Deps, request: Request, reply: Reply) -> Result<Payload> {
    let id = request.param("id");
    if let Some(refused) = refuse(&deps, &reply, id) {
        return refused;
    }
    let path = with_query(&agent_host_routes::read(id), &read_window(&request));
    let answer = forward_json(&deps, &reply, "GET", &path, None, ForwardOptions::default()).await?;
    note_seq_from(&deps, id, &answer);
    Ok(answer.into())
}

async fn thread_head(deps: Deps, head_route_missing_on: Rc<RefCell<Option<String>>>, request: Request, reply: Reply) -> Result<Payload> {
    let id = request.param("id");
    if let Some(refused) = refuse(&deps, &reply, id) {
        return refused;
    }
    let query = thread_head_query_of(|name| request.query_str(name));
    if let Some(problem) = thread_head_query_problem(&query) {
        return refuse_with(&reply, 400, AgentChatErrorCode::InvalidCommand, &problem);
    }
    let host_instance = || deps.host_instance_id.as_ref().and_then(|host_instance_id| host_instance_id());
    // Read BEFORE the request, and again after a route miss (below).
    let instance = host_instance();
    if instance.is_none() || *head_route_missing_on.borrow() != instance {
        let params: Vec<_> = thread_head_query_params(&query).into_iter().collect();
        let params: Vec<_> = params.iter().map(|(name, value)| (name.as_str(), Some(value.clone()))).collect();
        let path = with_query(&agent_host_routes::head(id), &params);
        let response = match deps.client.json("GET", &path, None, HostJsonInit::default()).await {
            Ok(response) => response,
            Err(error) => {
                if !error.is::<HostUnavailableError>() {
                    deps.error(&format!("agent host proxy failed on a thread head {error:?}"));
                }
                return host_unavailable(&reply);
            }
        };
        if !is_host_route_miss(&response) {
            let Some(value) = response.value.filter(|value| !value.is_null()) else {
                return unreadable(&reply);
            };
            if response.status < 400 {
                note_head_seq(&deps, id, &value);
            }
            return reply.code(response.status).send(value);
        }
        // Kept only when the same instance was adopted before and after the answer: a host swapped mid-request may be the one that has the
        // route, and it is asked again on the next read.
        if instance.is_some() && host_instance() == instance {
            *head_route_missing_on.borrow_mut() = instance;
        }
    }
    let mut answer = forward_json(&deps, &reply, "GET", &agent_host_routes::read(id), None, ForwardOptions::default()).await?;
    note_seq_from(&deps, id, &answer);
    if let Forwarded::Value(Value::Object(value)) = &mut answer
        && value.get("kind").and_then(Value::as_str) == Some("snapshot")
        && let Some(thread @ Value::Object(_)) = value.get_mut("thread")
    {
        let thread: ThreadSnapshotPayload = json::from_value(thread.take())?;
        return Ok(Payload::json(&thread_head_of(&thread, &query)));
    }
    Ok(answer.into())
}

async fn catalog(deps: Deps, request: Request, reply: Reply) -> Result<Payload> {
    let id = request.param("id");
    let Some(summary) = (deps.chat_session)(id) else {
        return thread_not_found(&reply);
    };
    let of = |source, slash_commands, skills| Ok(Payload::json(&ThreadCatalogResponse { thread_id: id.to_owned(), source, slash_commands, skills }));
    if summary.profile_id.as_ref().and_then(Option::as_deref).unwrap_or_default().is_empty() {
        return of(ThreadCatalogSource::None, vec![], vec![]);
    }
    if (deps.is_host_healthy)() {
        match deps.client.json("GET", &agent_host_routes::catalog(id), None, HostJsonInit::default()).await {
            Ok(answer) => {
                // The host's lists cross as they came, so a field this daemon does not know reaches the client.
                if answer.status == 200
                    && let Some(Value::Object(mut value)) = answer.value
                    && value.get("live") == Some(&Value::Bool(true))
                    && let (Some(slash_commands @ Value::Array(_)), Some(skills @ Value::Array(_))) = (value.remove("slashCommands"), value.remove("skills"))
                {
                    return Ok(serde_json::json!({
                        "threadId": id,
                        "source": ThreadCatalogSource::Session,
                        "slashCommands": slash_commands,
                        "skills": skills,
                    })
                    .into());
                }
            }
            Err(error) if error.is::<HostUnavailableError>() => {}
            Err(error) => deps.warn(&format!("agent chat: the catalog of {id} could not be read from the host {error:?}")),
        }
    }
    let mut fallback = None;
    if let Some(profile_catalog) = &deps.profile_catalog {
        match profile_catalog(summary).await {
            Ok(catalog) => fallback = catalog,
            Err(error) => deps.warn(&format!("agent chat: the profile catalog of {id} could not be read {error:?}")),
        }
    }
    let ProfileCatalog { slash_commands, skills } = fallback.unwrap_or_default();
    of(ThreadCatalogSource::Profile, slash_commands, skills)
}

async fn visual_page(deps: Deps, request: Request, reply: Reply) -> Result<Payload> {
    const RESTARTING: &str = "The agent host is restarting. Try again in a moment.";
    const GONE: &str = "This page is gone.";
    let (id, attachment_id, query) = (request.param("id"), request.param("attachmentId"), request.query());
    if !deps.visual_urls.verify(id, attachment_id, query.get("exp"), query.get("sig")) {
        return refuse_visual(&reply, 403, "This page link has expired. Reopen the thread to show it again.");
    }
    if !is_html_render_attachment_id(attachment_id) || (deps.chat_session)(id).is_none() {
        return refuse_visual(&reply, 404, GONE);
    }
    if !(deps.is_host_healthy)() {
        return refuse_visual(&reply, 503, RESTARTING);
    }
    let path = match (deps.attachment_path)(id.to_owned(), attachment_id.to_owned()).await {
        Ok(path) => path,
        Err(error) => {
            if !error.is::<HostUnavailableError>() {
                deps.error(&format!("agent visual resolve failed {error:?}"));
            }
            return refuse_visual(&reply, 503, RESTARTING);
        }
    };
    let Some(path) = path else { return refuse_visual(&reply, 404, GONE) };
    let Some(info) = fs::stat(&path).await.ok().filter(|info| info.is_file()) else {
        return refuse_visual(&reply, 404, GONE);
    };
    for (name, value) in VISUAL_PAGE_HEADERS {
        reply.header(name, *value);
    }
    reply.header("Content-Length", info.size.to_string()).send(fs::create_read_stream(&path, ReadStreamOptions::default()))
}

// --- helpers ---

impl AgentChatRouteDeps {
    fn warn(&self, line: &str) {
        if let Some(logger) = &self.logger {
            logger.warn(line);
        }
    }
    fn error(&self, line: &str) {
        if let Some(logger) = &self.logger {
            logger.error(line);
        }
    }
}

/// The §6.2 envelope, answered in one place so no route invents a shape.
fn refuse_with(reply: &Reply, status: i64, code: AgentChatErrorCode, message: &str) -> Result<Payload> {
    reply.code(status).send_json(&AgentChatErrorEnvelope::new(code, message))
}

fn thread_not_found(reply: &Reply) -> Result<Payload> {
    refuse_with(reply, 404, AgentChatErrorCode::ThreadNotFound, "No chat session with that id.")
}

const HOST_UNAVAILABLE: &str = "The agent host is restarting. Retry the same commandId.";

fn host_unavailable(reply: &Reply) -> Result<Payload> {
    refuse_with(reply, 503, AgentChatErrorCode::HostUnavailable, HOST_UNAVAILABLE)
}

fn unreadable(reply: &Reply) -> Result<Payload> {
    refuse_with(reply, 502, AgentChatErrorCode::HostUnavailable, "The agent host returned an unreadable response.")
}

/// Why a route of the chat `id` cannot serve now: no such tab, else no healthy host.
fn refuse(deps: &AgentChatRouteDeps, reply: &Reply, id: &str) -> Option<Result<Payload>> {
    if (deps.chat_session)(id).is_none() {
        return Some(thread_not_found(reply));
    }
    (!(deps.is_host_healthy)()).then(|| host_unavailable(reply))
}

/// `request.body ?? {}`.
fn body_of(request: &Request) -> Value {
    request.body_value().filter(|body| !body.is_null()).unwrap_or_else(|| Map::new().into())
}

/// The search answer of a host with no usable index. The query is echoed clamped to the same bound the host applies, and `""` when there was
/// none.
fn unindexed_search(q: Option<&str>) -> ThreadSearchResponse {
    // Code points, as the host clamps it: a cut by UTF-16 unit could split an astral character and echo a lone surrogate back as the `query`.
    let query = q.unwrap_or_default().chars().take(THREAD_SEARCH_MAX_QUERY_CHARS).collect();
    ThreadSearchResponse { query, hits: vec![], truncated: false, indexed: false }
}

/// The named keys of a query exactly as the client sent them (an empty value, and every value of a repeated key), in order, for a route whose
/// host judges them itself. `""` when none is present, so a request without them stays the route's bare path.
fn verbatim_query(query: &Query, keys: &[&str]) -> String {
    let mut params = UrlSearchParams::new();
    for key in keys {
        for one in query.value(key).into_iter().flat_map(HeaderValue::values) {
            params.append(key, one);
        }
    }
    let suffix = params.to_string();
    if suffix.is_empty() { suffix } else { format!("?{suffix}") }
}

/// `request.query[name]` as a value to forward: a repeated one crosses as `URLSearchParams` reads a list.
fn asked(request: &Request, name: &str) -> Option<String> {
    request.query().value(name).map(ToString::to_string)
}

/// What the two thread reads forward. `window` (`ThreadReadWindow`) crosses as-is; the host reads only the values it knows.
fn read_window(request: &Request) -> [(&'static str, Option<String>); 3] {
    let agent_rows = agent_rows_mode_of(request.query_str(AGENT_ROWS_QUERY_PARAM).as_deref());
    [
        ("after", asked(request, "after")),
        ("window", asked(request, "window")),
        (AGENT_ROWS_QUERY_PARAM, agent_rows.map(|mode| mode.as_str().to_owned())),
    ]
}

fn with_query(path: &str, query: &[(&str, Option<String>)]) -> String {
    let mut params = UrlSearchParams::new();
    for (key, value) in query {
        if let Some(value) = value.as_deref().filter(|value| !value.is_empty()) {
            params.set(key, value);
        }
    }
    let suffix = params.to_string();
    if suffix.is_empty() { path.to_owned() } else { format!("{path}?{suffix}") }
}

/// The §7.7 overlay, applied only to a value shaped like a provider snapshot.
fn overlay_auth(deps: &AgentChatRouteDeps, provider: &mut Value) {
    let Some(managed_accounts) = &deps.managed_accounts else { return };
    let is_string = |value: Option<&Value>| value.is_some_and(Value::is_string);
    let snapshot = is_string(provider.get("id"))
        && is_string(provider.get("status"))
        && provider.get("auth").is_some_and(|auth| is_string(auth.get("status")));
    if snapshot {
        let AgentAccountsResponse { accounts, defaults } = managed_accounts();
        *provider = overlay_managed_account_auth(provider.take(), &accounts, Some(&defaults));
    }
}

/// What [`forward_json`] gives back: the host's value for the handler to return, or the answer it gave on the reply itself.
enum Forwarded {
    Value(Value),
    Sent(Payload),
}
impl From<Forwarded> for Payload {
    fn from(answer: Forwarded) -> Self {
        match answer {
            Forwarded::Value(value) => value.into(),
            Forwarded::Sent(payload) => payload,
        }
    }
}

#[derive(Default)]
struct ForwardOptions<'a> {
    /// Answer a host 404 with 200 and this value instead, decided before anything is sent. Only for a route where the host can 404 for one
    /// reason alone: it predates the route (see the search route).
    not_found: Option<&'a dyn Fn() -> Value>,
    /// Overrides the host client's default bound on the answer's headers.
    timeout_ms: Option<i64>,
}

/// One bounded hop. The host's status and body are passed through verbatim, including its error envelope, so the client sees exactly one
/// description of a failure, whichever layer produced it (§6.2).
async fn forward_json(
    deps: &AgentChatRouteDeps,
    reply: &Reply,
    method: &str,
    path: &str,
    body: Option<Value>,
    options: ForwardOptions<'_>,
) -> Result<Forwarded> {
    let response = match deps.client.json(method, path, body, HostJsonInit { timeout_ms: options.timeout_ms }).await {
        Ok(response) => response,
        Err(error) => {
            if !error.is::<HostUnavailableError>() {
                deps.error(&format!("agent host proxy failed on {path} {error:?}"));
            }
            return host_unavailable(reply).map(Forwarded::Sent);
        }
    };
    if let Some(not_found) = options.not_found.filter(|_| response.status == 404) {
        reply.code(200);
        return Ok(Forwarded::Value(not_found()));
    }
    reply.code(response.status);
    if let Some(value) = response.value.filter(|value| !value.is_null()) {
        return Ok(Forwarded::Value(value));
    }
    // A non-JSON body from the host is a bug on its side; never leak it raw.
    if str16::trim(&response.raw).is_empty() {
        return reply.send(()).map(Forwarded::Sent);
    }
    deps.warn(&format!("agent host answered non-JSON on {path}"));
    unreadable(reply).map(Forwarded::Sent)
}

/// [`forward_json`] for a handler that only returns its answer.
async fn forward(deps: &AgentChatRouteDeps, reply: &Reply, method: &str, path: &str, body: Option<Value>) -> Result<Payload> {
    Ok(forward_json(deps, reply, method, path, body, ForwardOptions::default()).await?.into())
}

/// A host that predates a route answers its generic route miss: 404 `THREAD_NOT_FOUND` "No route for …" (`server/http_server.rs`), never a
/// refusal of the thread itself.
fn is_host_route_miss(response: &HostJsonResponse) -> bool {
    let Some(error) = response.value.as_ref().filter(|_| response.status == 404).and_then(|value| value.get("error")) else { return false };
    error.get("code").and_then(Value::as_str) == Some("THREAD_NOT_FOUND")
        && error.get("message").and_then(Value::as_str).is_some_and(|message| message.starts_with("No route for"))
}

/// A head names the thread's sequence as a snapshot does: noted alike ([`note_seq_from`]). A number that is no integer is no sequence.
fn note_head_seq(deps: &AgentChatRouteDeps, id: &str, value: &Value) {
    if let Some(seq) = value.get("seq").and_then(Value::as_f64).and_then(rt::num::safe_int) {
        (deps.note_seq)(id, seq);
    }
}

/// Remember the sequence a §6.3 read served, so a reconnect resumes from it.
fn note_seq_from(deps: &AgentChatRouteDeps, id: &str, answer: &Forwarded) {
    let Forwarded::Value(row) = answer else { return };
    match row.get("kind").and_then(Value::as_str) {
        Some("snapshot") => {
            if let Some(thread) = row.get("thread") {
                note_head_seq(deps, id, thread);
            }
        }
        Some("events") => note_head_seq(deps, id, row),
        _ => {}
    }
}

/// Pipe the host's NDJSON straight to the client.
///
/// Three things matter and are all here on purpose:
/// - **backpressure**: `pipe()` pauses the upstream when the downstream socket stops draining, so a slow browser cannot grow daemon memory;
/// - **cancellation**: the upstream is destroyed on client disconnect, or the host would keep a subscription alive for a reader that is gone;
/// - **no buffering**: the response is hijacked, so Fastify neither serializes nor buffers it, and `:hb` comment lines reach the client
///   immediately; the gzip a client may ask for flushes every write (`ndjson_forward.rs`).
async fn pipe_stream(deps: &AgentChatRouteDeps, request: &Request, reply: &Reply, path: &str) -> Result<Payload> {
    let controller = Rc::new(AbortController::new());
    let aborted = controller.clone();
    request.raw().on_close(move || aborted.abort());
    let init = HostOpenInit {
        headers: [("accept".to_owned(), "application/x-ndjson".to_owned())].into_iter().collect(),
        signal: Some(controller.signal()),
        timeout_ms: Some(15_000),
        ..Default::default()
    };
    let upstream = match deps.client.open("GET", path, init).await {
        Ok(upstream) => upstream,
        Err(error) => {
            let answer = if request.raw().destroyed() { Ok(Payload::Undefined) } else { host_unavailable(reply) };
            if !error.is::<HostUnavailableError>() {
                deps.error(&format!("agent chat stream failed to open {error:?}"));
            }
            return answer;
        }
    };

    if upstream.status != 200 {
        // Read the host's error envelope and answer with it rather than an empty stream the client would sit on.
        let raw = upstream.body.collect_bytes().await?;
        let raw = String::from_utf8_lossy(&raw);
        let payload = json::parse(&raw).ok().filter(|payload| !payload.is_null());
        let payload = payload.unwrap_or_else(|| json::to_value(&AgentChatErrorEnvelope::new(AgentChatErrorCode::HostUnavailable, HOST_UNAVAILABLE)));
        return reply.code(upstream.status).send(payload);
    }

    reply.hijack();
    let socket = reply.raw();
    // A cold open's snapshot is megabytes of JSON that no proxy in front of us compresses (`ndjson_forward.rs`), so the daemon does, for a
    // client that asks.
    let gzip = accepts_gzip(request.headers().value("accept-encoding")).then(create_streaming_gzip);
    let mut headers = vec![
        ("content-type", "application/x-ndjson; charset=utf-8"),
        ("cache-control", "no-cache, no-transform"),
        ("connection", "keep-alive"),
        // Proxy buffering would hold the heartbeat and every event until a buffer filled: the whole point of the stream is that it does not.
        ("x-accel-buffering", "no"),
    ];
    if gzip.is_some() {
        headers.push(("content-encoding", "gzip"));
    }
    headers.push(("vary", "accept-encoding"));
    socket.write_head(200, headers)?;
    let forwarder = NdjsonForwarder::new();
    let quiet = forwarder.clone();
    let heartbeat = set_interval(DAEMON_STREAM_HEARTBEAT_MS, move || _ = quiet.heartbeat_if_idle(DAEMON_STREAM_HEARTBEAT_MS / 2));
    let finished = Rc::new(Cell::new(false));
    let abort = upstream.abort.clone();
    let teardown = move || {
        heartbeat.clear();
        controller.abort();
        abort();
    };
    let done = {
        let (finished, teardown, socket, forwarder) = (finished.clone(), teardown.clone(), socket.clone(), forwarder.clone());
        move || {
            if finished.replace(true) {
                return;
            }
            teardown();
            // Ending the forwarder drains what it still holds, then ends the encoder (which writes its trailer) and the socket, through the
            // pipes below.
            if !socket.destroyed() {
                forwarder.end();
            }
        }
    };
    let (closed, encoder) = (forwarder.clone(), gzip.clone());
    socket.on_close(move || {
        finished.set(true);
        teardown();
        closed.destroy();
        if let Some(encoder) = &encoder {
            encoder.destroy();
        }
    });
    let failed = done.clone();
    upstream.body.on_error(move |_| failed());
    upstream.body.on_end(done);
    // Backpressure end to end: a socket that stops draining pauses the encoder, which pauses the forwarder, which pauses the host's response.
    upstream.body.pipe_no_end(&forwarder);
    match &gzip {
        Some(gzip) => _ = forwarder.pipe(gzip).pipe(socket),
        None => _ = forwarder.pipe(socket),
    }
    Ok(Payload::Undefined)
}

#[cfg(test)]
#[path = "proxy_routes_test.rs"]
mod proxy_routes_test;
