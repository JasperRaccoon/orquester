//! Health, server info, the daemon, app and remotes config, and the local shutdown.
use super::{answer, body, end, given, on, refuse};
use crate::daemon_index::config_files::{queue_app_config_write, queue_daemon_config_write, read_app_config_file, read_remotes_file, sanitize_daemon_config, write_json_file};
use crate::daemon_index::server::{ServerContext, ServerMode};
use crate::daemon_index::services::present;
use fastify::{Payload, Reply, Request};
use orq_agent_chat_3::agent_chat::limit_recovery::LimitRecoveryPrefs;
use orq_api_5::api_pkg::connection::{ORQUESTER_PROTOCOL_VERSION, ORQUESTER_SERVICE};
use orq_api_5::api_pkg::{HealthResponse, ServerCapabilities, ServerInfoResponse};
use orq_config_3::config_pkg::{
    AppConfig, DaemonConfig, apply_app_config_update, auto_compact_limits_for, expand_vars, parse_daemon_config, parse_remotes_config,
};
use orq_root_1::daemon_config::{hash_password, migrate_http_password};
use orq_root_5::build_info::read_web_build;
use rt::fs::MkdirOptions;
use rt::json::Value;
use rt::{Result, console, fs, json, str16};
use serde_json::json;
use std::rc::Rc;

/// What the config GET masks a secret with, and a client may echo back.
const MASK: &str = "********";

/// Health, `/api/info`, the daemon and client config, the protect-archived toggle and, on the unix socket, the shutdown.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    // Public liveness only: the daemon id, version, mode and transports are not disclosed to unauthenticated callers (they are behind
    // /api/info). The service marker and the wire protocol generation are: a client must tell "not an Orquester daemon" and "incompatible
    // protocol" from "unreachable" before it signs in.
    app.get("/health", |_, _| async {
        answer(&HealthResponse { ok: true, service: Some(ORQUESTER_SERVICE.to_owned()), protocol: Some(ORQUESTER_PROTOCOL_VERSION) })
    });
    app.get("/api/info", on(ctx, info));
    app.get("/api/config/daemon", on(ctx, |ctx, _, _| async move { answer(&sanitize_daemon_config(&ctx.config.borrow())) }));
    app.get("/api/config/client", on(ctx, |ctx, _, _| async move { answer(&*ctx.client_config) }));
    app.put("/api/config/daemon", on(ctx, put_daemon_config));
    // Deliberately on BOTH transports, unlike the full daemon config: it guards a client-side UI curtain, not the daemon's security posture,
    // and the remote web client must be able to flip it.
    app.put("/api/config/daemon/protect-archived", on(ctx, put_protect_archived));
    if ctx.options.mode == ServerMode::Local {
        app.post("/api/daemon/shutdown", on(ctx, shutdown));
    }
}

/// app.json and remotes.json, which the clients share.
pub(in crate::daemon_index) fn register_app_config(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    app.get("/api/config/app", on(ctx, |ctx, _, _| async move { answer(&read_app_config_file(&ctx.resolved.app_config_file).await) }));
    app.put("/api/config/app", on(ctx, put_app_config));
    app.get("/api/config/remotes", on(ctx, |ctx, _, _| async move { answer(&read_remotes_file(&ctx.resolved.remotes_file).await.remotes) }));
    app.put("/api/config/remotes", on(ctx, put_remotes));
}

async fn info(ctx: Rc<ServerContext>, _request: Request, _reply: Reply) -> Result<Payload> {
    let build = present(&ctx.services.build_info, "version")?;
    let bus = present(&ctx.services.broadcaster, "position")?.broadcaster();
    let (data_dir, workspaces_dir) = (ctx.resolved.daemon_dir.clone(), ctx.resolved.workspaces_dir());
    let web_build = match json::non_empty(ctx.options.serve_web.as_deref()) {
        Some(dir) => read_web_build(dir).await,
        None => None,
    };
    answer(&ServerInfoResponse {
        name: "Orquester daemon".to_owned(),
        version: Some(build.version),
        build: Some(build.commit.as_deref().map(|commit| str16::slice(commit, 0, 12).into_owned())),
        commit: Some(build.commit),
        data_dir,
        workspaces_dir,
        protocol: Some(ORQUESTER_PROTOCOL_VERSION),
        web_build: Some(web_build),
        events: Some(bus.position()),
        capabilities: ServerCapabilities { terminals: true, sessions: true, agents: true, docker: false },
    })
}

/// What a queued daemon.json save came to: the saved config, or the refusal's code and message.
type SaveOutcome = std::result::Result<DaemonConfig, (&'static str, &'static str)>;

/// Update daemon.json. Security boundary: only over the local unix socket. An external HTTP client can read but not change it.
async fn put_daemon_config(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    if ctx.options.mode == ServerMode::Remote {
        return refuse(&reply, 403, "FORBIDDEN", "Daemon config can only be changed locally over the unix socket.");
    }
    let body = body(&request);
    let mut http_patch = given(&body, "transports").and_then(|transports| given(transports, "http")).and_then(Value::as_object).cloned().unwrap_or_default();
    // The username is not editable here, but a client may echo back a GET response in which it was masked: drop the sentinel, so the real
    // one is never overwritten by it.
    if http_patch.get("username").and_then(Value::as_str) == Some(MASK) {
        json::delete(&mut http_patch, "username");
    }

    // Merge + persist + apply inside the shared daemon.json queue. The merge too: every value it carries over from the live config must be
    // read AFTER any queued write ahead of us landed, or a toggle that won the race gets overwritten with the value sampled before it.
    let queued = ctx.clone();
    let outcome = queue_daemon_config_write(async move { save_daemon_config(&queued, &body, http_patch).await }).await?;
    let merged = match outcome {
        Ok(merged) => merged,
        Err((code, message)) => return refuse(&reply, 400, code, message),
    };
    // A new password signs every device out; API tokens stay.
    ctx.auth.sessions.sync_password(merged.transports.http.password_hash.as_deref()).await;
    let resolved = &ctx.resolved;
    let workspaces_dir = expand_vars(&merged.workspaces_dir, &resolved.vars);
    let fs_root = json::non_empty(merged.transports.http.fs_root.as_deref()).map_or_else(|| workspaces_dir.clone(), |root| expand_vars(root, &resolved.vars));
    resolved.workspaces_dir.replace(workspaces_dir.clone());
    resolved.fs_root.replace(fs_root);
    resolved.logs_dir.replace(expand_vars(&merged.logs_dir, &resolved.vars));
    let _ = fs::mkdir(&workspaces_dir, MkdirOptions::RECURSIVE).await;
    // The TypeScript engine preload has the workspaces root baked in: rewrite it for the new one.
    present(&ctx.services.plugins, "workspacesChanged")?.workspaces_changed().detach();
    // Boxes get tooling preloads that bake in the new root.
    if let Some(boxes) = &ctx.services.box_wiring {
        boxes.workspaces_changed();
    }
    let reload_http = ctx.services.reload_http.borrow().clone();
    if let Some(reload_http) = reload_http {
        rt::spawn(reload_http()).detach();
    }
    answer(&sanitize_daemon_config(&ctx.config.borrow()))
}

async fn save_daemon_config(ctx: &ServerContext, body: &Value, http_patch: json::Map<String, Value>) -> Result<SaveOutcome> {
    let current = ctx.config.borrow().clone();
    // A new plaintext password (when provided) is hashed; otherwise the existing hash stays. Plaintext is never persisted, so the config
    // schema never sees it: its length is checked here.
    let password_hash = match http_patch.get("password").filter(|password| json::truthy(password)) {
        Some(Value::String(password)) if password == MASK => current.transports.http.password_hash.clone(),
        Some(Value::String(password)) if str16::len(password) >= 8 => Some(hash_password(password)?),
        Some(_) => return Ok(Err(("INVALID_CONFIG", "The password needs at least 8 characters."))),
        None => current.transports.http.password_hash.clone(),
    };
    let mut http = json::to_value(&current.transports.http).as_object().cloned().unwrap_or_default();
    http.extend(http_patch);
    json::delete(&mut http, "password");
    match password_hash {
        Some(hash) => http.insert("passwordHash".to_owned(), hash.into()),
        None => json::delete(&mut http, "passwordHash"),
    };
    let document = json!({
        "version": 1,
        "workspacesDir": given(body, "workspacesDir").cloned().unwrap_or_else(|| current.workspaces_dir.as_str().into()),
        "logsDir": given(body, "logsDir").cloned().unwrap_or_else(|| current.logs_dir.as_str().into()),
        // Not managed by this route: carried through, so a config save can't silently reset it.
        "protectArchivedData": current.protect_archived_data,
        "transports": { "http": http },
    });
    let Ok(merged) = parse_daemon_config(&document) else {
        return Ok(Err(("INVALID_CONFIG", "Invalid daemon config.")));
    };
    if merged.transports.http.enabled && json::non_empty(merged.transports.http.password_hash.as_deref()).is_none() {
        return Ok(Err(("PASSWORD_REQUIRED", "Enabling external HTTP access requires a password (min 8 chars).")));
    }
    write_json_file(&ctx.resolved.config_path, &json::to_value(&merged)).await?;
    // Apply live in-process (no daemon restart). Sessions (PTYs) and the unix transport are untouched.
    ctx.config.replace(merged.clone());
    Ok(Ok(merged))
}

async fn put_protect_archived(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let Some(enabled) = body(&request).get("enabled").and_then(Value::as_bool) else {
        return refuse(&reply, 400, "INVALID_CONFIG", "`enabled` must be a boolean.");
    };
    // Persist ONLY the field this route manages: a remote client can hit it, and serializing the whole in-memory config would let a UI curtain
    // toggle silently overwrite any on-disk divergence (e.g. a hand edit since boot). An unreadable file fails the request instead of being
    // healed from memory: boot always materializes daemon.json, and the live config has env-derived values baked in (the
    // ORQUESTER_HTTP_PASSWORD hash, host, port).
    //
    // The whole read-modify-write runs in the shared queue, and the in-memory flag flips only AFTER the write landed: a failed write must
    // answer 500 with memory and disk still agreeing.
    let queued = ctx.clone();
    let ok = queue_daemon_config_write(async move {
        let path = &queued.resolved.config_path;
        let persisted = match read_daemon_config(path, enabled).await {
            Ok(persisted) => persisted,
            Err(error) => {
                // A JSON error's message can quote the text, a hand-written password included.
                let detail = if error.name() == "SyntaxError" { "not JSON".to_owned() } else { format!("{error:?}") };
                console::error(&format!("Failed to read daemon config; refusing to overwrite it {detail}"));
                return Ok(false);
            }
        };
        write_json_file(path, &json::to_value(&persisted)).await?;
        queued.config.borrow_mut().protect_archived_data = enabled;
        Ok(true)
    })
    .await?;
    if !ok {
        return refuse(&reply, 500, "CONFIG_UNREADABLE", "daemon.json is unreadable; refusing to overwrite it.");
    }
    answer(&sanitize_daemon_config(&ctx.config.borrow()))
}

async fn read_daemon_config(path: &str, protect_archived_data: bool) -> Result<DaemonConfig> {
    let mut persisted = parse_daemon_config(&json::parse(&fs::read_file_to_string(path).await?)?)?;
    persisted.protect_archived_data = protect_archived_data;
    // Never write a plaintext password back out (boot already migrates the file; this guards a hand edit made since).
    migrate_http_password(&mut persisted)?;
    Ok(persisted)
}

async fn shutdown(ctx: Rc<ServerContext>, _request: Request, reply: Reply) -> Result<Payload> {
    present(&ctx.services.broadcaster, "publish")?.publish("daemon", "daemon.shutdown", json!({}));
    end(&reply, 204)
}

async fn put_app_config(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let queued = ctx.clone();
    match queue_app_config_write(async move { save_app_config(&queued, request.body_value().unwrap_or(Value::Null)).await }).await? {
        Some(merged) => answer(&merged),
        None => refuse(&reply, 400, "INVALID_CONFIG", "Invalid app config."),
    }
}

/// Merge `update` onto app.json; `None` when the result is no app config. A write the disk refuses is an error with its reason, not the
/// client's mistake.
async fn save_app_config(ctx: &ServerContext, update: Value) -> Result<Option<AppConfig>> {
    let file = &ctx.resolved.app_config_file;
    let current = read_app_config_file(file).await;
    // The file as written, unknown fields included; a missing or unreadable one is the defaults.
    let raw = fs::read_file_to_string(file).await.and_then(|text| json::parse(&text)).unwrap_or_else(|_| json::to_value(&current));
    // Field-wise per group, keeping what this build or the client does not know: an older client's `{agents}` lacks newer fields.
    let Ok(update) = apply_app_config_update(&raw, &update) else { return Ok(None) };
    write_json_file(file, &Value::Object(update.stored)).await?;
    let merged = update.config;
    let (now, before) = (&merged.agents, &current.agents);
    // A usage-limit setting moved: armed chats follow at once (off disarms, on re-arms).
    if (now.auto_resume_limited_chats != before.auto_resume_limited_chats || now.switch_account_on_usage_limit != before.switch_account_on_usage_limit)
        && let Some(limit_recovery) = &ctx.services.limit_recovery
    {
        limit_recovery
            .prefs_changed(LimitRecoveryPrefs { auto_resume: now.auto_resume_limited_chats, switch_account: now.switch_account_on_usage_limit });
    }
    // The idle-compaction setting moved: armed chats follow at once (off cancels, on arms).
    if (now.claude_idle_compaction != before.claude_idle_compaction
        || json::stringify(&now.claude_idle_compaction_by_account) != json::stringify(&before.claude_idle_compaction_by_account))
        && let Some(idle_compaction) = &ctx.services.idle_compaction
    {
        idle_compaction.prefs_changed();
    }
    // OpenCode takes its autocompact limits when its server starts: idle servers restart now, busy ones once idle. The other agents' chats
    // pick theirs up at their next message.
    if json::stringify(&auto_compact_limits_for(now, "opencode")) != json::stringify(&auto_compact_limits_for(before, "opencode"))
        && let Some(agent_chat) = ctx.services.agent_chat.clone()
    {
        rt::spawn(async move { agent_chat.recycle_idle_open_code_servers().await }).detach();
    }
    // Agent SSH: the Include line goes into (or out of) ~/.ssh/config at once.
    if now.ssh_config_include != before.ssh_config_include {
        let (agent_ssh, enabled) = (ctx.services.agent_ssh.borrow().clone(), now.ssh_config_include);
        if let Some(agent_ssh) = agent_ssh {
            rt::spawn(async move { agent_ssh.set_include_enabled(enabled).await }).detach();
        }
    }
    Ok(Some(merged))
}

async fn put_remotes(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    // A body that is no list is refused: read as an empty one it would erase every saved server.
    let remotes = request.body_value().filter(Value::is_array);
    let Some(parsed) = remotes.and_then(|remotes| parse_remotes_config(&json!({ "version": 1, "remotes": remotes })).ok()) else {
        return refuse(&reply, 400, "INVALID_CONFIG", "Invalid remotes config.");
    };
    write_json_file(&ctx.resolved.remotes_file, &json::to_value(&parsed)).await?;
    answer(&parsed.remotes)
}
