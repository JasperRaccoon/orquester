//! Host status and storage, agents' past conversations, the registry and templates, usage, and `/api/open`.
use super::{answer, body, given, on, refuse};
use crate::daemon_index::config_files::read_app_config_file;
use crate::daemon_index::server::ServerContext;
use crate::daemon_index::services::{Services, UsageTokens, present};
use fastify::{Payload, Reply, Request};
use orq_agent_host_orchestration_1::registry_pkg::{ProjectTemplateDef, TEMPLATES};
use orq_api_5::api_pkg::{
    AgentConversationsResponse, KillProcessResponse, ProjectTemplateOptionSummary, ProjectTemplateSummary, ProjectTemplateVariantSummary,
    ProjectTemplatesResponse, SystemProcessRole, SystemProcessesScope,
};
use orq_config_3::config_pkg::fs::assert_inside_fs_root;
use orq_root_1::usage_pricing_store::{UsagePricingStore, UsagePricingUnavailableError, UsagePricingValidationError};
use orq_root_2::usage_history::{UsageHistoryQuery, parse_usage_history_range};
use orq_root_5::agent_conversations::{AgentConversationOptions, list_agent_conversations};
use orq_root_5::system_status::{KillResult, ProtectedPid, SystemStatusOptions, SystemStatusService};
use orq_root_5::tmux::session_path;
use orq_root_6::registry::is_bin_on_path;
use orq_storage_1::storage::action_routes::{StorageActionRouteDeps, register_storage_action_routes};
use orq_storage_1::storage::routes::{StorageRoutesDeps, register_storage_routes};
use rt::json::{Value, truthy_opt};
use rt::path::resolve;
use rt::{Result, json, num};
use std::rc::Rc;

/// The system, storage, registry, template and usage routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    register_status(ctx);

    // Host storage (Settings → Host status → Storage): the gdu scans and the tree query, then the guarded delete/rename/download. Not
    // confined to the fs root: the storage guard decides; both transports, like killing a process here.
    if let Some(storage) = &ctx.services.storage {
        register_storage_routes(app, StorageRoutesDeps { service: storage.scans.clone(), guard: storage.guard.clone() });
        let (closer, notifier) = (ctx.clone(), ctx.clone());
        register_storage_action_routes(
            app,
            StorageActionRouteDeps {
                guard: storage.guard.clone(),
                tree: storage.scans.clone(),
                close_tree_users: Rc::new(move |canonical, raw| {
                    let (ctx, canonical, raw) = (closer.clone(), canonical.to_owned(), raw.to_owned());
                    Box::pin(async move { ctx.close_tree_users(&canonical, &raw).await })
                }),
                notify_workspaces_changed: Rc::new(move |parent| {
                    let (ctx, parent) = (notifier.clone(), parent.to_owned());
                    Box::pin(async move {
                        ctx.notify_workspaces_changed(&parent).await;
                        Ok(())
                    })
                }),
                supported: cfg!(target_os = "linux"),
                remove_as_root: None,
            },
        );
    }

    app.get("/api/agents/conversations", on(ctx, conversations));
    app.get("/api/registry", on(ctx, |ctx, _, _| async move { answer(&present(&ctx.services.registry, "list")?.list()) }));
    // The static catalog plus this host's availability, probed per request, so a tool installed from a terminal session lights its template up
    // on the next modal open. The command is never run here (the client types it into a terminal tab), so availability is probed against the
    // SESSION PATH rather than the daemon's own: the card must match what that shell can run.
    app.get("/api/templates", |_, _| async {
        let path = session_path();
        answer(&ProjectTemplatesResponse { templates: TEMPLATES.iter().map(|template| template_summary(template, &path)).collect() })
    });
    app.get("/api/usage", on(ctx, |ctx, request, _| async move {
        answer(&present(&ctx.services.usage, "snapshot")?.snapshot(refresh(&request)).await)
    }));
    app.get("/api/usage/tokens", on(ctx, |ctx, request, _| async move {
        answer(&present(&ctx.services.usage_tokens, "snapshot")?.snapshot(refresh(&request)).await?)
    }));
    app.get("/api/usage/chat-threads", on(ctx, chat_thread_usage));
    app.get("/api/usage/history", on(ctx, usage_history));
    app.get("/api/usage/prices", on(ctx, |ctx, _, reply| async move {
        match &ctx.services.usage_pricing {
            Some(pricing) => answer_prices(&ctx.services, pricing),
            None => prices_unavailable(&reply),
        }
    }));
    app.put("/api/usage/prices", on(ctx, put_prices));
    // Read fresh, like a launch does: this is what the next Claude session gets.
    app.get("/api/usage/subagent-cache-ttl", on(ctx, |ctx, _, _| async move {
        let mode = read_app_config_file(&ctx.resolved.app_config_file).await.agents.claude_subagent_cache_ttl;
        answer(&present(&ctx.services.subagent_cache_ttl, "status")?.status(mode).await?)
    }));
}

/// The registry's version, install and update runs, and `/api/open`.
pub(in crate::daemon_index) fn register_registry_actions(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    app.get("/api/registry/:id/version", on(ctx, |ctx, request, _| async move {
        answer(&present(&ctx.services.registry, "version")?.version(request.param("id")).await?)
    }));
    app.post("/api/registry/:id/install", on(ctx, |ctx, request, _| async move {
        answer(&present(&ctx.services.registry, "install")?.install(request.param("id"))?)
    }));
    app.post("/api/registry/:id/update", on(ctx, |ctx, request, _| async move {
        answer(&present(&ctx.services.registry, "update")?.update(request.param("id"))?)
    }));
    // Launch an ide/file-explorer/browser on a path (fire-and-forget).
    app.post("/api/open", on(ctx, |ctx, request, reply| async move {
        let body = body(&request);
        if !truthy_opt(body.get("targetId")) || !truthy_opt(body.get("path")) {
            return refuse(&reply, 400, "INVALID_REQUEST", "targetId and path required.");
        }
        answer(&present(&ctx.services.registry, "openTarget")?.open_target(&json::string(&body["targetId"]), &json::string(&body["path"]))?)
    }));
}

fn refresh(request: &Request) -> bool {
    request.query().get("refresh") == Some("1")
}

/// Host resources, every process on the host (this daemon's own tree marked managed), and the TCP ports the managed processes listen on.
/// Best-effort: a /proc entry that vanished mid-scan is skipped, never a 500, and off Linux each route answers `supported: false`. No
/// background poller: resources are computed on demand behind a short cache.
fn register_status(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    let host_pids = {
        let services = ctx.services.clone();
        move || match &services.agent_chat {
            Some(agent_chat) => agent_chat.protected_pids(),
            None => Ok(Vec::new()),
        }
    };
    let (sessions, resolved) = (ctx.services.sessions.clone(), ctx.resolved.clone());
    let status = SystemStatusService::new(SystemStatusOptions {
        fs_root: Rc::new(move || resolved.fs_root()),
        tmux_socket: ctx.resolved.tmux_socket.clone(),
        list_session_ids: Rc::new(move || sessions.iter().flat_map(|sessions| sessions.list(None)).map(|session| session.id).collect()),
        // The agent host is infrastructure, not a user process: refused the way the tmux server is. Provider CHILDREN stay legal targets.
        protected_pids: Some({
            let host_pids = host_pids.clone();
            Rc::new(move || {
                let protect = |pid| ProtectedPid {
                    pid,
                    label: "the agent host that runs your chat threads".to_owned(),
                    role: Some(SystemProcessRole::AgentHost),
                };
                Ok(host_pids()?.into_iter().map(protect).collect())
            })
        }),
        // The agent host runs in a service session the pane pids exclude from the daemon-tree roots: without this a runaway
        // `codex`/`opencode` child of a chat thread answers PROCESS_NOT_MANAGED.
        extra_root_pids: Some(Rc::new(host_pids)),
    });
    let with_status = |run: StatusHandler| {
        let status = status.clone();
        move |request: Request, reply: Reply| run(status.clone(), request, reply)
    };
    app.get("/api/system/resources", with_status(|status, _, _| Box::pin(async move { answer(&status.resources().await) })));
    // `?scope=host` lists the whole host; without it only the daemon's own tree, which is all an older client knows how to show.
    app.get("/api/system/processes", with_status(|status, request, _| Box::pin(async move {
        let scope = if request.query().get("scope") == Some("host") { SystemProcessesScope::Host } else { SystemProcessesScope::Tree };
        answer(&status.processes(scope).await)
    })));
    // One process' expanded row: exe, cwd, open fds and cgroup, read on demand.
    app.get("/api/system/processes/:pid", with_status(|status, request, reply| Box::pin(async move {
        match status.process_details(num::number(request.param("pid"))).await {
            Some(details) => answer(&details),
            None => refuse(&reply, 400, "INVALID_PID", "Invalid pid."),
        }
    })));
    // Guarded: refused for any pid outside this daemon's tree, and for the daemon and the tmux server themselves. SIGTERM unless the body asks
    // for SIGKILL. The service's own code is passed through, so a client can tell a bad request, a protected target and an unsupported host.
    app.post("/api/system/processes/kill", with_status(|status, request, reply| Box::pin(async move {
        let body = body(&request);
        match status.kill(body.get("pid").map_or(f64::NAN, num::number_value), given(&body, "signal")).await {
            KillResult::Killed { killed, signal } => answer(&KillProcessResponse { ok: true, killed, signal: Some(signal) }),
            KillResult::Refused { code, error } => refuse(&reply, 400, code.as_str(), &error),
        }
    })));
    app.get("/api/system/ports", with_status(|status, _, _| Box::pin(async move { answer(&status.ports().await) })));
}

type StatusHandler = fn(Rc<SystemStatusService>, Request, Reply) -> rt::LocalBoxFuture<'static, Result<Payload>>;

/// Past conversations of every installed agent for one project, merged and newest-first, read out of each CLI's own history dir. Fail-soft on
/// purpose: a missing/invalid/out-of-sandbox path or an unreadable history answers an empty list, since this only feeds a "resume" picker.
async fn conversations(ctx: Rc<ServerContext>, request: Request, _reply: Reply) -> Result<Payload> {
    let query = request.query();
    let found = async {
        let path = json::non_empty(query.get("path"))?;
        // Sandbox gate only. The LOOKUP uses the lexical path: agents key their history by the path a session was launched with, which is the
        // workspaces path as listed to the client.
        assert_inside_fs_root(&ctx.resolved.fs_root(), path).await.ok()?;
        let accounts = ctx.services.agent_accounts.as_ref()?.list().ok()?.accounts;
        // The daemon dir lets the scan reach the MANAGED agent homes, not just the daemon's own HOME.
        let options = AgentConversationOptions {
            daemon_dir: ctx.resolved.daemon_dir.clone(),
            account_ids: accounts.into_iter().map(|account| account.id).collect(),
        };
        Some(list_agent_conversations(&resolve(&[path]), options).await)
    };
    answer(&AgentConversationsResponse { conversations: found.await.unwrap_or_default() })
}

fn template_summary(template: &ProjectTemplateDef, path: &str) -> ProjectTemplateSummary {
    let missing: Vec<String> = template.requires.iter().filter(|bin| !is_bin_on_path(bin, Some(path))).map(|bin| (*bin).to_owned()).collect();
    ProjectTemplateSummary {
        id: template.id.to_owned(),
        name: template.name.to_owned(),
        category: template.category.to_owned(),
        icon: template.icon.to_owned(),
        requires: template.requires.iter().map(|bin| (*bin).to_owned()).collect(),
        variants: template
            .variants
            .iter()
            .map(|variant| ProjectTemplateVariantSummary {
                id: variant.id.to_owned(),
                name: variant.name.to_owned(),
                icon: variant.icon.to_owned(),
                command: variant.command.to_owned(),
                options: variant
                    .options
                    .iter()
                    .map(|option| ProjectTemplateOptionSummary {
                        id: option.id.to_owned(),
                        label: option.label.to_owned(),
                        flag_on: option.flag_on.to_owned(),
                        flag_off: option.flag_off.to_owned(),
                        default_on: option.default_on,
                    })
                    .collect(),
            })
            .collect(),
        available: missing.is_empty(),
        missing,
    }
}

/// Grok's and OpenCode's usage from Orquester's own chat logs ("Orquester chats only").
async fn chat_thread_usage(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let query = request.query();
    let Some(agent @ ("grok" | "opencode")) = query.get("agent") else {
        return refuse(&reply, 400, "INVALID_REQUEST", "agent must be grok or opencode.");
    };
    let Some(usage) = ctx.services.chat_thread_usage.clone() else {
        return refuse(&reply, 503, "UNAVAILABLE", "Chat usage is not available.");
    };
    answer(&usage.snapshot(agent).await?)
}

/// The Usage view's history from the ledger. The chat logs are read and merged first; the transcripts' last scan is merged as the ledger is
/// read (`refresh=1` waits for a scan). Until the first transcript scan is in, the answer says `scanning` (and asks for that scan).
async fn usage_history(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let query = request.query();
    let Some(range) = parse_usage_history_range(query.get("range")) else {
        return refuse(&reply, 400, "INVALID_REQUEST", "range must be 24h or <N>d with N from 1 to 90.");
    };
    let Some(history) = &ctx.services.usage_history else {
        return refuse(&reply, 503, "UNAVAILABLE", "Usage history is not available.");
    };
    let usage_tokens: Rc<dyn UsageTokens> = present(&ctx.services.usage_tokens, "recompute")?;
    if refresh(&request) {
        usage_tokens.clone().recompute().await?;
    } else if !history.has_ingested(&*usage_tokens) {
        usage_tokens.clone().request_recompute();
    }
    if let Some(chats) = &ctx.services.chat_thread_usage {
        chats.clone().refresh().await;
        history.ingest(chats.clone());
    }
    let scanning = !history.has_ingested(&*usage_tokens);
    answer(&history.query(&UsageHistoryQuery { range, time_zone: query.get("tz").map(str::to_owned), scanning }))
}

fn prices_unavailable(reply: &Reply) -> Result<Payload> {
    refuse(reply, 503, "UNAVAILABLE", "Usage prices are not available.")
}

fn answer_prices(services: &Services, pricing: &UsagePricingStore) -> Result<Payload> {
    answer(&pricing.response(services.usage_history.as_ref().map(|history| history.seen_models()).unwrap_or_default()))
}

/// A price edit applies to all past and future usage: costs are priced when they are read.
async fn put_prices(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let Some(pricing) = &ctx.services.usage_pricing else { return prices_unavailable(&reply) };
    if let Err(error) = pricing.update(request.body_value().unwrap_or(Value::Null)).await {
        let status = if error.is::<UsagePricingValidationError>() {
            400
        } else if error.is::<UsagePricingUnavailableError>() {
            503
        } else {
            return Err(error);
        };
        return refuse(&reply, status, error.code().unwrap_or(""), error.message());
    }
    answer_prices(&ctx.services, pricing)
}
