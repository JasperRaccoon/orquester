//! The routes other modules own over the shared services (to-dos, saved prompts, identities, plugins, workflows, profiles, …) and Web Push.
use super::{answer, body, end, filled, on, refuse, text};
use crate::daemon_index::server::{ServerContext, ServerMode};
use crate::daemon_index::services::present;
use fastify::{Payload, Reply};
use orq_agent_profile_2::agent_profile::daemon_mcp::{
    DaemonMcpAccountHome, DaemonMcpDetector, DaemonMcpIdentity, DaemonMcpRoutesMode, DaemonMcpServersRoutesDeps, DaemonMcpSources,
    list_project_dirs, register_daemon_mcp_servers_routes,
};
use orq_agent_profile_2::agent_profile::routes::{AgentProfileRouteDeps, register_agent_profile_routes};
use orq_agent_profile_infra_1::agent_profile::homes::resolve_agent_homes;
use orq_api_5::api_pkg::{AgentProfileAgentId, PushSubscribeRequest, PushSubscriptionKeys, PushTestResponse};
use orq_auth_1::auth::sessions::AuthSessionStore;
use orq_boxes_service_2::self_update::routes::{SelfUpdateRoutesDeps, register_self_update_routes};
use orq_config_3::config_pkg::{DaemonConfig, agent_profile_imports_dir};
use orq_devices_hosts_2::tailnet::routes::{TailnetRoutesDeps, register_tailnet_routes};
use orq_github_links_1::github_links::routes::{GitHubLinkRoutesDeps, register_git_hub_link_routes};
use orq_html_preview_1::gpt_image::routes::{GptImageRoutesDeps, register_gpt_image_routes};
use orq_html_preview_1::plugins::routes::{PluginRoutesDeps, register_plugin_routes};
use orq_knowledge_1::knowledge::service::KnowledgeRoutesMode;
use orq_mcp_7::session_profiles::routes::{SessionProfileRouteDeps, register_session_profile_routes};
use orq_repo_identities_1::repo_identities::routes::{RepoIdentityRoutesDeps, register_repo_identity_routes};
use orq_root_3::composer_drafts::{ComposerDraftRouteDeps, register_composer_draft_routes};
use orq_root_3::recent_projects::describe_project_path;
use orq_root_3::saved_prompts::{SavedPromptRoutesDeps, register_saved_prompt_routes};
use orq_root_5::push::{is_valid_push_endpoint, register_push_notify_route};
use orq_root_5::todo_items::register_todo_toggle_route;
use orq_root_5::todos::{TodoError, TodoPatch};
use orq_secret_files_2::secret_files::routes::{SecretFilesRoutesDeps, register_secret_files_routes};
use orq_workflows_1::workflows::reference_index::WorkflowReferenceIndex;
use orq_workflows_2::workflows::routes::{ProjectPathTarget, WorkflowRouteDeps, register_workflow_routes};
use rt::json::Value;
use rt::path::join;
use rt::{Error, Result, console, env, json, str16};
use std::cell::RefCell;
use std::rc::Rc;

/// Declare the to-do and push routes and mount every module's own.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    register_todos(ctx);
    register_libraries(ctx);
    register_plugins(ctx);
    register_workflows(ctx);
    register_profiles(ctx);
    register_push(ctx);
}

/// Answer an error of a to-do route: a `TodoError`'s status, else 500, always TODO_ERROR.
fn todo_error(reply: &Reply, error: &Error) -> Result<Payload> {
    let status = error.downcast_ref::<TodoError>().map_or(500, |todo| todo.status);
    refuse(reply, status, "TODO_ERROR", error.message())
}

/// `body[name]` of a to-do, which must be a string when it is there (`undefined`: not given).
fn todo_text(body: &Value, name: &str) -> Result<Option<String>> {
    match body.get(name) {
        None => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(TodoError::new(400, format!("{name} must be a string")).into()),
    }
}

/// To-do lists: daemon-owned, synced checklists (channel "todos"), on both transports.
fn register_todos(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    app.get(
        "/api/todos",
        on(ctx, |ctx, request, reply| async move {
            let (scope, ref_key) = (request.query_str("scope"), request.query_str("refKey"));
            let scope = scope.as_deref().filter(|scope| matches!(*scope, "workspace" | "project"));
            let (Some(scope), Some(ref_key)) = (scope, json::non_empty(ref_key.as_deref())) else {
                return refuse(&reply, 400, "BAD_REQUEST", "scope and refKey required");
            };
            answer(&present(&ctx.services.todos, "list")?.list(scope, ref_key))
        }),
    );

    app.post(
        "/api/todos",
        on(ctx, |ctx, request, reply| async move {
            let body = body(&request);
            let create = async {
                let todos = present(&ctx.services.todos, "create")?;
                if let Some(manager) = todos.clone().manager() {
                    manager.require_writable()?;
                }
                let (scope, ref_key) = (text(&body, "scope").unwrap_or(""), text(&body, "refKey").unwrap_or(""));
                // A missing scope or project is the service's own refusal, before the name is read.
                let name = if body["name"].is_null() { Ok(None) } else { todo_text(&body, "name") };
                let name = match name {
                    Err(error) if matches!(scope, "workspace" | "project") && !ref_key.is_empty() => return Err(error),
                    name => name.ok().flatten(),
                };
                todos.create(scope, ref_key, name.as_deref()).await
            };
            match create.await {
                Ok(record) => reply.code(201).send(Payload::json(&record)),
                Err(error) => todo_error(&reply, &error),
            }
        }),
    );

    app.put(
        "/api/todos/:id",
        on(ctx, |ctx, request, reply| async move {
            let body = body(&request);
            let update = async {
                let (id, todos) = (request.param("id"), present(&ctx.services.todos, "update")?);
                // An unknown to-do is refused before its patch is read.
                let unknown = todos.clone().manager().is_some_and(|todos| todos.get(id).is_none());
                let patch = if unknown { TodoPatch::default() } else { TodoPatch { name: todo_text(&body, "name")?, body: todo_text(&body, "body")? } };
                todos.update(id, patch).await
            };
            match update.await {
                Ok(record) => answer(&record),
                Err(error) => todo_error(&reply, &error),
            }
        }),
    );

    app.delete(
        "/api/todos/:id",
        on(ctx, |ctx, request, reply| async move {
            let delete = async { present(&ctx.services.todos, "delete")?.delete(request.param("id")).await };
            match delete.await {
                Ok(()) => end(&reply, 204),
                Err(error) => todo_error(&reply, &error),
            }
        }),
    );
}

/// The workflow store's reference index, read per request.
fn workflow_references(ctx: &Rc<ServerContext>) -> Rc<dyn Fn() -> Option<Rc<WorkflowReferenceIndex>>> {
    let services = ctx.services.clone();
    Rc::new(move || match &services.workflow_references {
        Some(read) => Some(read()),
        None => services.workflows.as_ref().map(|workflows| workflows.references.clone()),
    })
}

/// The workspaces root, read per request (`PUT /api/config/daemon` can move it).
fn workspaces_dir(ctx: &Rc<ServerContext>) -> Rc<dyn Fn() -> String> {
    let resolved = ctx.resolved.clone();
    Rc::new(move || resolved.workspaces_dir())
}

/// Saved prompts, the to-do toggle, composer drafts, repo identities, link previews, secrets and self-update: on both transports, the
/// bearer hook gates HTTP.
fn register_libraries(ctx: &Rc<ServerContext>) {
    let (app, services) = (&ctx.app, &ctx.services);
    // `createdBy` and the pin refusal read the server-stamped principal, and the list rows carry `usedByWorkflows` (with each workflow's
    // workspace) from the workflow store's reference index.
    if let Some(service) = services.saved_prompts.clone() {
        register_saved_prompt_routes(
            app,
            SavedPromptRoutesDeps { service, workflow_references: Some(workflow_references(ctx)), workspaces_dir: Some(workspaces_dir(ctx)) },
        );
    }
    // The atomic to-do item toggle beside the other /api/todos routes (update_todos toggle).
    if let Some(todos) = services.todos.clone().and_then(|todos| todos.manager()) {
        register_todo_toggle_route(app, todos);
    }
    if let Some(service) = services.composer_drafts.clone() {
        let services = services.clone();
        let is_chat_session = Rc::new(move |id: &str| services.agent_chat.as_ref().is_some_and(|agent_chat| agent_chat.has_chat(id)));
        register_composer_draft_routes(app, ComposerDraftRouteDeps { service, is_chat_session });
    }

    // Repo identities: no ?token= exemption (clients fetch icon bytes with auth).
    if let Some(service) = services.repo_identities.clone() {
        register_repo_identity_routes(app, RepoIdentityRoutesDeps { service, lookup: None });
    }
    // GitHub link previews (the chat's link pills).
    if let Some(service) = services.github_links.clone() {
        register_git_hub_link_routes(app, GitHubLinkRoutesDeps { service });
    }
    if let Some(service) = services.secret_files.clone() {
        register_secret_files_routes(app, SecretFilesRoutesDeps { service, logger: None });
    }
    // Secrets management: changes are the owner's alone.
    if let Some(secrets) = &services.secrets {
        secrets.register_routes(app);
    }
    if let Some(service) = services.self_update.clone() {
        register_self_update_routes(app, SelfUpdateRoutesDeps { service });
    }
}

/// The built-in plugins and what they add, on both transports.
fn register_plugins(ctx: &Rc<ServerContext>) {
    let (app, services) = (&ctx.app, &ctx.services);
    // Enabling downloads and runs a verified binary, which is no more than a remote user can do already (installing agent CLIs, running
    // shells), and nothing here is secret.
    if let Some(plugins) = services.plugins.clone() {
        register_plugin_routes(app, PluginRoutesDeps { plugins });
    }
    // Knowledge Graph: in-chat tools reach these through the unix app's in-process client with the agent's stamped principal, the only
    // identity the worker routes accept, which are therefore the unix app's alone.
    if let Some(knowledge) = &services.knowledge {
        let mode = if ctx.options.mode == ServerMode::Remote { KnowledgeRoutesMode::Remote } else { KnowledgeRoutesMode::Local };
        knowledge.register_routes(app, mode);
    }
    // Ephemeral AI VMs.
    if let Some(boxes) = &services.boxes {
        boxes.register_routes(app);
    }
    // Devices, the hub proxy too (the desktop app's relay reaches it here).
    if let Some(devices) = &services.devices {
        devices.register_routes(app);
    }
    // Machines: agents see only visible machines, owner-only writes.
    if let Some(machines) = &services.machines {
        machines.register_routes(app);
    }
    if let Some(service) = services.gpt_image.clone() {
        register_gpt_image_routes(app, GptImageRoutesDeps { service, logger: None });
    }
    // Tailnet: owner-only but for previews.
    if let Some(service) = services.tailnet.clone() {
        register_tailnet_routes(app, TailnetRoutesDeps { service });
    }
}

/// Automated workflows: definitions, runs, logs, secrets. Both transports; secret values are write-only.
fn register_workflows(ctx: &Rc<ServerContext>) {
    let services = &ctx.services;
    let (Some(service), Some(secrets), Some(run_store)) =
        (services.workflows.clone(), services.workflow_secrets.clone(), services.workflow_runs.clone())
    else {
        return;
    };
    let (engine, prompts, workspaces_dir) = (services.clone(), services.clone(), workspaces_dir(ctx));
    register_workflow_routes(
        &ctx.app,
        WorkflowRouteDeps {
            service,
            secrets,
            run_store,
            engine: Rc::new(move || engine.workflow_engine.borrow().clone()),
            saved_prompt_ids: Rc::new(move || prompts.saved_prompts.as_ref().map(|prompts| prompts.all_ids()).unwrap_or_default()),
            // `?projectPath=` names `<workspaces_dir>/<ws>/<project>`.
            project_path_filter: Rc::new(move |project_path| {
                let root = workspaces_dir();
                let described = describe_project_path(&root, project_path)?;
                Some(ProjectPathTarget { path: join(&[&root, &described.workspace, &described.name]), workspace: described.workspace })
            }),
            projects: services.workflow_projects.clone(),
            agent_catalog_ready: services.workflow_catalog_ready.clone(),
        },
    );
}

/// What tells this daemon's own /mcp from another server's.
struct ThisDaemon {
    sessions: Rc<AuthSessionStore>,
    config: Rc<RefCell<DaemonConfig>>,
}

impl DaemonMcpIdentity for ThisDaemon {
    fn verify_bearer(&self, token: &str) -> bool {
        // A peek: finding a token in a config file is not a use of it.
        self.sessions.verify_with(Some(token), false).is_some()
    }
    fn http_port(&self) -> Option<i64> {
        Some(self.config.borrow().transports.http.port)
    }
    fn public_origins(&self) -> Vec<String> {
        env::get("ORQUESTER_PUBLIC_URL").map(|url| str16::trim(&url).to_owned()).filter(|url| !url.is_empty()).into_iter().collect()
    }
    fn env(&self, name: &str) -> Option<String> {
        env::get(name)
    }
}

/// Each agent CLI's global config, the per-session Agent Profiles and the daemon-pointing MCP servers. Both transports; MCP secret values
/// never leave the daemon.
fn register_profiles(ctx: &Rc<ServerContext>) {
    let (app, services) = (&ctx.app, &ctx.services);
    let imports_dir = agent_profile_imports_dir(&ctx.resolved.base_dir);
    if let Some(profiles) = services.agent_profile.clone() {
        let deps = AgentProfileRouteDeps { service: profiles.clone(), previews: profiles, imports_dir: imports_dir.clone() };
        register_agent_profile_routes(app, deps);
    }
    // A delete's `expectWorkflowUses` (the delete guard) is checked against the workflow store's reference index in the delete's own step.
    if let Some(service) = services.session_profiles.clone() {
        register_session_profile_routes(
            app,
            SessionProfileRouteDeps { service, imports_dir, workflow_references: Some(workflow_references(ctx)) },
        );
    }

    // Every MCP server in a CLI's user config (system home and every managed account home) or a project-level config that reaches THIS
    // daemon's /mcp, by its bearer (the transport's own constant-time check; the credential never leaves the daemon) or its URL. GET on
    // both transports; the card preview's check is socket-only.
    let (accounts, profiles, projects_root) = (services.clone(), services.clone(), ctx.resolved.clone());
    let detector = DaemonMcpDetector::new(
        Rc::new(ThisDaemon { sessions: ctx.auth.sessions.clone(), config: ctx.config.clone() }),
        DaemonMcpSources {
            homes: resolve_agent_homes(&env::all(), json::non_empty(Some(&ctx.resolved.vars.userhome))),
            account_homes: Rc::new(move |agent| {
                let services = accounts.clone();
                Box::pin(async move {
                    if agent == AgentProfileAgentId::Opencode {
                        return Ok(Vec::new());
                    }
                    let agent_accounts = present(&services.agent_accounts, "list")?;
                    let listed = agent_accounts.list()?.accounts.into_iter().filter(|account| account.agent.as_str() == agent.as_str());
                    listed
                        .map(|account| Ok(DaemonMcpAccountHome { home: agent_accounts.home_path(agent.as_str(), &account.id)?, id: account.id }))
                        .collect()
                })
            }),
            projects: Rc::new(move || {
                let root = projects_root.workspaces_dir();
                Box::pin(async move { Ok(list_project_dirs(&root).await) })
            }),
            workspaces_root: workspaces_dir(ctx),
            logger: Some(console::console()),
        },
    );
    register_daemon_mcp_servers_routes(
        app,
        DaemonMcpServersRoutesDeps {
            detector: Rc::new(detector),
            mode: if ctx.options.mode == ServerMode::Remote { DaemonMcpRoutesMode::Remote } else { DaemonMcpRoutesMode::Local },
            current: Some(Rc::new(move |agent, id, replaced| {
                let services = profiles.clone();
                Box::pin(async move { present(&services.agent_profile, "mcpCandidate")?.mcp_candidate(agent, &id, &replaced).await })
            })),
        },
    );
}

/// Web Push (PWA attention notifications), on both transports: an answer never carries the VAPID private key.
fn register_push(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    // Public VAPID key + subscription count. Triggers lazy VAPID generation.
    app.get("/api/push/info", on(ctx, |ctx, _request, _reply| async move { answer(&present(&ctx.services.push, "info")?.info().await?) }));

    // Register (upsert) a browser subscription.
    app.post(
        "/api/push/subscriptions",
        on(ctx, |ctx, request, reply| async move {
            let body = body(&request);
            let keys = body.get("keys").unwrap_or(&Value::Null);
            let endpoint = body.get("endpoint").filter(|endpoint| json::truthy(endpoint)).map(json::string);
            let (Some(endpoint), Some(p256dh), Some(auth)) = (endpoint, filled(keys, "p256dh"), filled(keys, "auth")) else {
                return refuse(&reply, 400, "INVALID_REQUEST", "endpoint and keys required.");
            };
            if !is_valid_push_endpoint(&endpoint) {
                return refuse(&reply, 400, "INVALID_REQUEST", "endpoint must be a public https URL.");
            }
            let subscription = PushSubscribeRequest {
                endpoint,
                keys: PushSubscriptionKeys { p256dh: p256dh.to_owned(), auth: auth.to_owned() },
                user_agent: text(&body, "userAgent").map(str::to_owned),
            };
            present(&ctx.services.push, "subscribe")?.subscribe(subscription).await?;
            end(&reply, 204)
        }),
    );

    // Remove a subscription by endpoint.
    app.delete(
        "/api/push/subscriptions",
        on(ctx, |ctx, request, reply| async move {
            let body = body(&request);
            if !json::truthy_opt(body.get("endpoint")) {
                return refuse(&reply, 400, "INVALID_REQUEST", "endpoint required.");
            }
            // Anything but a string is no subscription's.
            present(&ctx.services.push, "unsubscribe")?.unsubscribe(text(&body, "endpoint").unwrap_or("")).await?;
            end(&reply, 204)
        }),
    );

    // Send a test push to every subscription; returns how many were delivered.
    app.post(
        "/api/push/test",
        on(ctx, |ctx, _request, _reply| async move { answer(&PushTestResponse { sent: present(&ctx.services.push, "sendTest")?.send_test().await? }) }),
    );

    // `notify_user`'s push: rate-limited by the request's principal.
    if let Some(push) = ctx.services.push.clone() {
        register_push_notify_route(app, push);
    }
}
