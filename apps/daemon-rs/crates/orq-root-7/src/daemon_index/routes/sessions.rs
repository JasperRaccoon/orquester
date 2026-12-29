//! Agent chats, sessions (`/api/sessions`), their uploads, output streams and, on the socket, the agents' hook events.
use super::{answer, body, end, given, no_method, on, refuse, text, words};
use crate::daemon_index::server::{ServerContext, ServerMode};
use crate::daemon_index::services::{Services, present};
use crate::daemon_index::uploads::{relayed_upload_closes_connection, session_uploads_dir, upload_file_name};
use fastify::{Fastify, Fields, Payload, Reply, Request};
use orq_agent_chat_2::agent_chat::secret_requests::{SecretRequestRouteDeps, register_secret_request_routes};
use orq_agent_chat_3::agent_chat::chat_sessions::ChatSessionError;
use orq_agent_chat_3::agent_chat::limit_recovery_routes::{UsageLimitRouteDeps, register_usage_limit_routes};
use orq_agent_chat_3::agent_chat::proxy_routes::{AgentChatRouteDeps, register_agent_chat_routes};
use orq_agent_chat_5::agent_chat::owner::{INVALID_OWNER, parse_session_owner};
use orq_agent_chat_5::agent_chat::service::{CreateAgentChatRequest, UploadAttachmentQuery};
use orq_agent_chat_6::agent_chat::lineage_routes::{LineageRouteDeps, register_lineage_routes};
use orq_agent_chat_6::agent_chat::scheduled_prompt_routes::{ScheduledPromptRouteDeps, register_scheduled_prompt_routes};
use orq_api_5::api_pkg::{
    AgentEventRequest, AgentEventSource, CreateSessionRequest, MAX_INITIAL_COMMAND, RegistryKind, SessionStatus, SessionSummary, SessionUploadResponse,
};
use orq_auth_1::agent_tools::routes::register_agent_tools_runtime_routes;
use orq_boxes_providers_1::boxes::temporary::routes::register_temporary_box_routes;
use orq_root_5::upload_stream::{
    UploadTooLargeError, accept_raw_body, declared_length_exceeds_cap, discard_upload, is_upload_too_large, receive_upload, refuse_upload,
    upload_temp_path,
};
use orq_root_6::sessions::{ISessionManager, RenameSessionOptions, SessionError, resume_launch_args};
use rt::fs::MkdirOptions;
use rt::json::Value;
use rt::path::join;
use rt::{Error, Result, fs, json, str16};
use serde_json::{Map, json};
use std::rc::Rc;

/// The chat routes and `/api/sessions`: PTYs and chat tabs are one list with one per-project order.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    // Every chat command and read, proxied to the agent host over its unix socket. On BOTH transports, inheriting their auth.
    if let Some(deps) = ctx.services.agent_chat.clone().and_then(|agent_chat| agent_chat.route_deps()) {
        register_chat_routes(app, &ctx.services, deps);
    }
    // Approval cards and agent tools: daemon-owned, both transports (the bearer hook guards remote).
    let agent_tools = ctx.services.agent_tools_runtime.borrow().clone();
    if let Some(runtime) = agent_tools {
        register_agent_tools_runtime_routes(app, &runtime);
    }
    // The temporary-box routes, both transports (ownership by the request's principal).
    let temporary_boxes = ctx.services.temporary_box_tools.borrow().clone();
    if let Some(tools) = temporary_boxes {
        register_temporary_box_routes(app, tools);
    }

    app.get("/api/sessions", on(ctx, |ctx, request, _| async move {
        answer(&sessions(&ctx, "list")?.list(super::query(&request).get("projectPath").map(json::string).as_deref()))
    }));
    app.post("/api/sessions", on(ctx, create));
    app.delete("/api/sessions/:id", on(ctx, |ctx, request, reply| async move {
        let closed = sessions(&ctx, "close")?.close(request.param("id"));
        end(&reply, if closed { 204 } else { 404 })
    }));
    app.put("/api/sessions/:id", on(ctx, rename));
    app.post("/api/sessions/reorder", on(ctx, reorder));
    app.post("/api/sessions/:id/input", on(ctx, |ctx, request, reply| async move {
        let body = body(&request);
        // A terminal takes text; that it refused anything else is not told.
        sessions(&ctx, "input")?.input(request.param("id"), text(&body, "data").unwrap_or(""));
        end(&reply, 204)
    }));
}

/// The sessions' hook events (socket only), uploads, resizes and output streams.
pub(in crate::daemon_index) fn register_io(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    if ctx.options.mode == ServerMode::Local {
        // Socket-only: sessions always run on the daemon's host, and the unix socket is the single-user trust boundary. 204 fail-open on unknown
        // events, so a hook can never break an agent.
        app.post("/api/sessions/:id/agent-event", on(ctx, agent_event));
    }
    let upload_ctx = ctx.clone();
    let _ = app.register(move |scope| async move {
        accept_raw_body(&scope);
        scope.post("/api/sessions/:id/upload", on(&upload_ctx, upload));
        Ok(())
    });
    app.post("/api/sessions/:id/resize", on(ctx, |ctx, request, reply| async move {
        let body = body(&request);
        // Anything but a number resizes nothing, as 0 does.
        let size = |name: &str| body.get(name).filter(|value| value.is_number()).and_then(json::num).map_or(0, |value| value as i64);
        sessions(&ctx, "resize")?.resize(request.param("id"), size("cols"), size("rows"));
        end(&reply, 204)
    }));
    app.get("/api/sessions/:id/output", on(ctx, output));
}

fn sessions(ctx: &ServerContext, method: &str) -> Result<Rc<dyn ISessionManager>> {
    present(&ctx.services.sessions, method)
}

/// A new tab opens after every tab of its project.
fn next_order(sessions: &dyn ISessionManager, project_path: &str) -> i64 {
    sessions.list(Some(project_path)).iter().fold(-1, |max, session| max.max(session.order)) + 1
}

/// The chat proxy, and the daemon-owned routes over a chat.
fn register_chat_routes(app: &Fastify, services: &Rc<Services>, deps: AgentChatRouteDeps) {
    let chat_session = deps.chat_session.clone();
    let (accepted, requested) = (services.clone(), services.clone());
    register_agent_chat_routes(
        app,
        AgentChatRouteDeps {
            on_stop_command: Some(Rc::new(move |id, command, body| {
                if let Some(stops) = &accepted.delegate_stops {
                    stops.command_accepted(id, command, body);
                }
            })),
            before_stop_command: Some(Rc::new(move |id, command, body| match &requested.delegate_stops {
                Some(stops) => stops.command_requested(id, command, body),
                None => Rc::new(|| ()),
            })),
            ..deps
        },
    );
    let is_chat_session: Rc<dyn Fn(&str) -> bool> = {
        let services = services.clone();
        Rc::new(move |id| services.agent_chat.as_ref().is_some_and(|agent_chat| agent_chat.has_chat(id)))
    };
    // Thread lineage: fork, merge back, the lineage read.
    let (lineage, forks) = (services.clone(), services.clone());
    register_lineage_routes(
        app,
        LineageRouteDeps {
            lineage: Rc::new(move || lineage.lineage.clone()),
            is_chat_session: is_chat_session.clone(),
            fork: Rc::new(move |parent_id, body| {
                let services = forks.clone();
                Box::pin(async move {
                    let agent_chat = present(&services.agent_chat, "chat")?;
                    let project_path = agent_chat.chat_summary(&parent_id).map(|parent| parent.project_path).unwrap_or_default();
                    let order = next_order(&*present(&services.sessions, "list")?, &project_path);
                    agent_chat.fork_session(&parent_id, body, order).await
                })
            }),
        },
    );
    // Usage-limit recovery: arm/cancel the automatic resume, resume now, switch and continue.
    let recovery = services.clone();
    register_usage_limit_routes(
        app,
        UsageLimitRouteDeps { recovery: Rc::new(move || recovery.limit_recovery.clone()), is_chat_session: is_chat_session.clone() },
    );
    // Scheduled prompts: schedule, cancel, send now.
    let scheduler = services.clone();
    register_scheduled_prompt_routes(
        app,
        ScheduledPromptRouteDeps { scheduler: Rc::new(move || scheduler.scheduled_prompts.clone()), is_chat_session },
    );
    // The `request_secret` cards: daemon-owned, never proxied to the host.
    if let Some(registry) = services.secret_requests.clone() {
        register_secret_request_routes(app, SecretRequestRouteDeps { registry, is_chat_session: Rc::new(move |id| chat_session(id).is_some()) });
    }
}

async fn create(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    let is_chat = text(&body, "kind") == Some("agent-chat");
    // Only a chat tab can be a workflow's, and its owner must parse.
    if body.get("owner").is_some() {
        match parse_session_owner(body.get("owner")) {
            Err(refusal) => return refuse(&reply, 400, INVALID_OWNER, refusal.message),
            Ok(_) if !is_chat => return refuse(&reply, 400, INVALID_OWNER, "owner is only accepted for agent-chat sessions."),
            Ok(_) => {}
        }
    }
    // A terminal launch naming an Agent Profile would silently start with the agent's Global setup, so it is refused (absent or null = Global).
    if !is_chat && given(&body, "profileId").is_some() {
        return refuse(
            &reply,
            400,
            "INVALID_PROFILE",
            "profileId is only accepted for agent-chat sessions: a terminal launch always uses the agent's own (Global) setup.",
        );
    }
    if is_chat {
        return match create_chat(&ctx, &body).await {
            Ok(summary) => answer(&summary),
            Err(error) => {
                let chat = error.downcast_ref::<ChatSessionError>();
                let code = chat.map_or("SESSION_UNAVAILABLE", |chat| chat.code.as_str());
                let mut refusal = Map::from_iter([("code".to_owned(), json!(code)), ("message".to_owned(), json!(error.message()))]);
                if let Some(owner) = chat.and_then(|chat| json::non_empty(chat.owner_session_id.as_deref())) {
                    refusal.insert("ownerSessionId".to_owned(), json!(owner));
                }
                reply.code(if code == "HOST_UNAVAILABLE" { 503 } else { 400 }).send(Value::Object(refusal))
            }
        };
    }
    // `initialCommand` is TYPED into the fresh PTY, so it gets the input route's trust, with two bounds that one can't have: one line, and no
    // control bytes. A launch command must not carry ESC, or a client could smuggle a terminal control sequence into a tab it never showed the
    // user.
    if let Some(command) = body.get("initialCommand") {
        let is_line = |command: &str| str16::len(command) <= MAX_INITIAL_COMMAND && !command.chars().any(|c| c.is_ascii_control());
        if !command.as_str().is_some_and(is_line) {
            let message = format!("initialCommand must be a single line of at most {MAX_INITIAL_COMMAND} characters.");
            return refuse(&reply, 400, "INVALID_INITIAL_COMMAND", &message);
        }
    }
    let launch = launch_request(&body);
    // "Resume this conversation" must never degrade into "start a fresh one": an unusable id (rejected shape, or an agent with no resume flags)
    // refuses the launch, instead of silently opening an empty session the user believes is their old one.
    if let Some(id) = launch.resume_conversation_id.as_deref().filter(|id| !str16::trim(id).is_empty()) {
        let entry = present(&ctx.services.registry, "get")?.get(&launch.ref_id);
        if entry.is_none_or(|entry| resume_launch_args(&entry, Some(id)).is_empty()) {
            return refuse(&reply, 400, "RESUME_UNAVAILABLE", "That conversation cannot be resumed with this agent.");
        }
    }
    let created = async { sessions(&ctx, "create")?.create(launch).await };
    let summary = match created.await {
        Ok(summary) => summary,
        Err(error) => {
            let message = if error.is::<SessionError>() { error.message() } else { "Failed to create session." };
            return refuse(&reply, 400, "SESSION_UNAVAILABLE", message);
        }
    };
    // Launching a tab in a project is the strongest "I'm working here" signal the daemon sees, so it feeds the shared recent-projects list itself
    // rather than trusting each client to report it.
    ctx.mark_recent_project(Some(&summary.project_path)).await;
    answer(&summary)
}

/// A chat tab: the tab record, then the host thread. It shares nothing with a terminal launch.
async fn create_chat(ctx: &ServerContext, body: &Value) -> Result<SessionSummary> {
    let agent_chat = present(&ctx.services.agent_chat, "createSession")?;
    let order = next_order(&*sessions(ctx, "list")?, text(body, "projectPath").unwrap_or(""));
    let summary = agent_chat.create_session(CreateAgentChatRequest::from_body(body), order).await?;
    // A knowledge indexer's worker chat runs in the plugin's own work dir: never a project.
    if summary.owner.as_ref().is_none_or(|owner| owner.kind() != "knowledge-indexer") {
        ctx.mark_recent_project(Some(&summary.project_path)).await;
    }
    Ok(summary)
}

/// A terminal launch as the backends read it: an odd field is as good as absent.
fn launch_request(body: &Value) -> CreateSessionRequest {
    let own = |name: &str| text(body, name).map(str::to_owned);
    let size = |name: &str| body.get(name).filter(|value| value.is_number()).and_then(json::num).map(|value| value as i64);
    CreateSessionRequest {
        kind: text(body, "kind").and_then(RegistryKind::from_name).unwrap_or(RegistryKind::Shell),
        ref_id: body.get("refId").map_or_else(|| "undefined".to_owned(), json::string),
        project_path: own("projectPath"),
        cwd: own("cwd"),
        cols: size("cols"),
        rows: size("rows"),
        title: own("title"),
        account_id: own("accountId"),
        resume_conversation_id: own("resumeConversationId"),
        initial_command: own("initialCommand"),
        box_id: own("boxId"),
        ..CreateSessionRequest::default()
    }
}

async fn rename(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    let options = RenameSessionOptions { seed: body.get("seed") == Some(&Value::Bool(true)) };
    let (sessions, id) = (sessions(&ctx, "rename")?, request.param("id"));
    let title = words(&body, "title", "title.trim");
    if title.is_err() && sessions.get(id).is_none() {
        return end(&reply, 404);
    }
    match sessions.rename(id, title?.unwrap_or(""), options) {
        Some(summary) => answer(&summary),
        None => end(&reply, 404),
    }
}

async fn reorder(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = request.body_value().filter(|body| !body.is_null()).unwrap_or_else(|| json!({ "projectPath": "", "ids": [] }));
    let ids = body.get("ids");
    let ids = ids.and_then(Value::as_array).ok_or_else(|| no_method("ids.forEach", ids))?;
    // An id's place is its position, whatever its neighbours are.
    let ids: Vec<String> = ids.iter().map(|id| id.as_str().unwrap_or("").to_owned()).collect();
    if let Some(project_path) = text(&body, "projectPath") {
        sessions(&ctx, "reorder")?.reorder(project_path, &ids);
    }
    end(&reply, 204)
}

async fn agent_event(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    let (Some(source), Some(event)) = (text(&body, "source").and_then(AgentEventSource::from_name), text(&body, "event")) else {
        return end(&reply, 204);
    };
    let event = AgentEventRequest { source, event: event.to_owned(), payload: body.get("payload").cloned() };
    let known = sessions(&ctx, "agentEvent")?.agent_event(request.param("id"), &event);
    end(&reply, if known { 204 } else { 404 })
}

/// Accept a file dropped/pasted onto a session, persist it to a daemon-private dir, and answer the absolute on-disk path (the client injects it
/// into the session so the running agent can read it). The client supplies only bytes + a name hint; the daemon controls the directory and the
/// final name, so there is no path-traversal surface. The bytes arrive as a RAW application/octet-stream body streamed to a temp file and
/// renamed into place; `receive_upload` enforces the shared cap.
async fn upload(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let id = request.param("id");
    let Some(session) = sessions(&ctx, "get")?.get(id) else {
        return refuse_upload(&reply, 404, "SESSION_NOT_FOUND", "Session does not exist.");
    };
    let too_large = || Error::from(UploadTooLargeError::new());
    if declared_length_exceeds_cap(&request.headers()) {
        return refuse_upload(&reply, 413, "UPLOAD_TOO_LARGE", too_large().message());
    }
    let query = request.query();
    if session.kind == RegistryKind::AgentChat {
        return upload_to_chat(&ctx, &request, &reply).await;
    }

    let name = upload_file_name(query.get("name").unwrap_or(""), query.get("type"));
    let dir = session_uploads_dir(&ctx.resolved.daemon_dir, id);
    let path = join(&[&dir, &name]);
    // As the key files: 0700 dir, 0600 file. A filesystem failure (disk full, permission denied, …) answers a clean error.
    let mut tmp = None;
    let stored = async {
        fs::mkdir(&dir, MkdirOptions { mode: 0o700, ..MkdirOptions::RECURSIVE }).await?;
        let tmp = tmp.insert(upload_temp_path(&dir)).as_str();
        let size = receive_upload(request.raw(), tmp, Some(0o600)).await?;
        // The clients skip 0-byte files; an empty body here is malformed: refuse it rather than handing the agent an empty file.
        if size == 0 {
            discard_upload(tmp).await;
            return Ok(None);
        }
        fs::rename(tmp, &path).await?;
        Ok(Some(SessionUploadResponse { path: path.clone(), name: name.clone(), size }))
    }
    .await;
    let error: Error = match stored {
        Ok(Some(stored)) => return answer(&stored),
        Ok(None) => return refuse(&reply, 400, "INVALID_REQUEST", "Empty upload."),
        Err(error) => error,
    };
    if let Some(tmp) = tmp {
        discard_upload(&tmp).await;
    }
    if error.is::<UploadTooLargeError>() {
        return refuse_upload(&reply, 413, "UPLOAD_TOO_LARGE", error.message());
    }
    refuse(&reply, if error.code() == Some("ENOSPC") { 507 } else { 500 }, "UPLOAD_FAILED", error.message())
}

/// A chat upload streams straight through to the agent host, which claims the file into the thread's attachment namespace, mints its id and
/// cleans it up with the rest of the thread. Every refusal here leaves the body unread, so it answers with `Connection: close`.
async fn upload_to_chat(ctx: &ServerContext, request: &Request, reply: &Reply) -> Result<Payload> {
    let Some(agent_chat) = ctx.services.agent_chat.clone() else {
        return refuse_upload(reply, 503, "HOST_UNAVAILABLE", "The agent host is restarting.");
    };
    let query = request.query();
    let query = UploadAttachmentQuery { name: query.get("name").map(str::to_owned), r#type: query.get("type").map(str::to_owned) };
    match agent_chat.upload_attachment(request.param("id"), query, request.raw().clone().into()).await {
        Ok(uploaded) => {
            // The host's answer is relayed as is: its `{error}` envelope is what the chat transport reads. A host refusal can still leave the body
            // unread, and then it closes the socket the same way.
            if relayed_upload_closes_connection(uploaded.status, Some(request.raw().complete())) {
                reply.header("connection", "close");
            }
            reply.code(uploaded.status).send(if uploaded.value.is_null() { Payload::Undefined } else { uploaded.value.into() })
        }
        // The cap is the caller's failure, never the host's.
        Err(error) if is_upload_too_large(&error) => {
            refuse_upload(reply, 413, "UPLOAD_TOO_LARGE", Error::from(UploadTooLargeError::new()).message())
        }
        Err(error) => {
            request.log().warn_with(Fields::err(&error), "agent chat attachment upload failed");
            refuse_upload(reply, 503, "HOST_UNAVAILABLE", "The agent host is restarting.")
        }
    }
}

/// Live output stream: the current buffer, then raw PTY bytes until the session exits or the client disconnects. Plain chunked HTTP, so it
/// works identically over the unix socket and over remote HTTP.
async fn output(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let id = request.param("id");
    let sessions = sessions(&ctx, "get")?;
    if sessions.get(id).is_none() {
        return end(&reply, 404);
    }
    // Capture the scrollback BEFORE hijacking, so a wait can't race the raw stream.
    let replay = sessions.scrollback(id).await;

    reply.hijack();
    // The client can hang up during the wait: its "close" then fired while no listener existed, and a subscription made below would last
    // until the session exits.
    if request.raw().destroyed() {
        return Ok(Payload::Undefined);
    }
    let raw = reply.raw();
    raw.write_head(200, [("content-type", "application/octet-stream"), ("cache-control", "no-cache"), ("x-accel-buffering", "no")])?;
    raw.write(replay.as_str());

    // The LIVE status after the wait: if the session exited while its scrollback was read, "exit" was already emitted with no subscriber, so one
    // installed below would never see an end and the client pane would hang.
    if sessions.get(id).is_none_or(|current| current.status == SessionStatus::Exited) {
        raw.end();
        return Ok(Payload::Undefined);
    }
    let (output, exit) = (raw.clone(), raw.clone());
    let subscription = sessions.subscribe(
        id,
        Rc::new(move |data| {
            output.write(data);
        }),
        Rc::new(move |_| exit.end()),
    );
    let _ = request.raw().on_close(move || subscription.off());
    Ok(Payload::Undefined)
}
