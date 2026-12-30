//! Workspaces and projects: `<workspaces>/<workspace>` and `<workspaces>/<workspace>/<project>` on disk, and the recent projects.
use super::{answer, body, end, filled, given, on, refuse, text};
use crate::daemon_index::server::ServerContext;
use crate::daemon_index::services::present;
use crate::daemon_index::workspaces_meta::{
    is_symlink, list_projects, list_workspaces, mutate_workspaces_meta, prune_archived_project, read_workspaces_meta, resolve_within_workspaces,
};
use fastify::{Fields, Payload, Reply, Request};
use orq_api_5::api_pkg::{
    ProjectCloneOutcome, ProjectCloneTransport, ProjectSummary, RepoVisibility, WORKSPACES_CHANGED_EVENT, WorkspaceSummary, WorkspacesChangedPayload,
};
use orq_boxes_service_1::boxes::service::projects::{CreateBoxProjectInput, is_box_location};
use orq_boxes_service_2::boxes::service::routes::send_box_error;
use orq_config_3::config_pkg::{WorkspaceMeta, WorkspacesConfig, is_valid_name};
use orq_providers_1::providers::types::CreateRepoOpts;
use orq_root_3::workflows::git_remote::clone_ref_problem;
use orq_root_5::account_error::AccountError;
use orq_root_6::accounts::{CloneOptions, CloneResult, CreatedRepo};
use rt::fs::{MkdirOptions, RmOptions};
use rt::json::Value;
use rt::path::join;
use rt::{Result, console, date, fs, json, str16};
use std::rc::Rc;

/// The workspace and project routes.
pub(in crate::daemon_index) fn register(ctx: &Rc<ServerContext>) {
    let app = &ctx.app;
    // Every change below tells the other clients, whichever way its route answers.
    let changed = ctx.clone();
    app.on_response(move |request, reply| std::future::ready(announce_change(&changed, &request, &reply)));
    app.get("/api/workspaces", on(ctx, |ctx, _, _| async move { answer(&workspaces(&ctx).await?) }));
    app.post("/api/workspaces", on(ctx, create_workspace));
    app.put("/api/workspaces/:workspace", on(ctx, update_workspace));
    app.get("/api/workspaces/:workspace/projects", on(ctx, projects));
    // Recent projects are daemon-owned, so every device sees the same list. The daemon also marks on session create; the POST is for the
    // pure-navigation interactions only a client knows about.
    app.get(
        "/api/projects/recent",
        on(ctx, |ctx, _, _| async move { answer(&present(&ctx.services.recent_projects, "list")?.list().await) }),
    );
    app.post("/api/projects/recent", on(ctx, mark_recent));
    app.put("/api/workspaces/:workspace/projects/:project", on(ctx, update_project));
    app.post("/api/workspaces/:workspace/projects", on(ctx, create_project));
    app.delete("/api/workspaces/:workspace/projects/:project", on(ctx, delete_project));
    app.delete("/api/workspaces/:workspace", on(ctx, delete_workspace));
}

fn announce_change(ctx: &ServerContext, request: &Request, reply: &Reply) -> Result<()> {
    let route = request.route_options().url;
    if ["GET", "HEAD"].contains(&request.method().as_str()) || reply.status_code() >= 300 || !route.is_some_and(|url| url.starts_with("/api/workspaces")) {
        return Ok(());
    }
    let workspace = match request.param("workspace") {
        "" => text(&body(request), "name").unwrap_or("").to_owned(),
        workspace => workspace.to_owned(),
    };
    let payload = json::to_value(&WorkspacesChangedPayload { workspace });
    present(&ctx.services.broadcaster, "publish")?.publish("projects", WORKSPACES_CHANGED_EVENT, payload);
    Ok(())
}

async fn workspaces(ctx: &ServerContext) -> Result<Vec<WorkspaceSummary>> {
    list_workspaces(&ctx.resolved.workspaces_dir(), &ctx.resolved.workspaces_meta_file).await
}

async fn create_workspace(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let body = body(&request);
    let name = text(&body, "name").unwrap_or("").to_owned();
    if !is_valid_name(&name) {
        return refuse(&reply, 400, "INVALID_NAME", "Invalid workspace name.");
    }
    let path = join(&[&ctx.resolved.workspaces_dir(), &name]);
    fs::mkdir(&path, MkdirOptions::RECURSIVE).await?;

    // MERGE the metadata entry, never replace it: `mkdir -p` succeeds on an existing dir, so this also fires for a workspace that is hidden
    // because it is archived, and replacing would wipe its per-project archive flags and its account. `is_archived` is reset on purpose:
    // the caller just asked for this workspace to exist, so it must be visible.
    let created_at = date::now_iso();
    let git_account_id = text(&body, "gitAccountId").map(str::to_owned);
    let entry = mutate_workspaces_meta(&ctx.resolved.workspaces_meta_file, {
        let name = name.clone();
        move |meta| {
            let previous = meta.workspaces.iter().find(|w| w.name == name).cloned();
            let (previous_account, previous_created_at, archived_projects) =
                previous.map_or_else(Default::default, |w| (w.git_account_id, Some(w.created_at), w.archived_projects));
            let next = WorkspaceMeta {
                name: name.clone(),
                git_account_id: git_account_id.or(previous_account),
                created_at: previous_created_at.unwrap_or(created_at),
                is_archived: false,
                archived_projects,
            };
            meta.workspaces.retain(|w| w.name != name);
            meta.workspaces.push(next.clone());
            next
        }
    })
    .await?;

    // Bind the git account (immutable): the include file and the global includeIf rule for this workspace's realpath. A failure must not
    // orphan the just-created dir and metadata.
    if let Some(account_id) = json::non_empty(entry.git_account_id.as_deref()) {
        let accounts = present(&ctx.services.accounts, "bindWorkspace")?;
        if let Err(error) = accounts.bind_workspace(account_id, &path).await {
            ctx.app.log().error_with(Fields::err(&error), "git account binding failed");
        }
    }
    ctx.workspaces_changed();

    answer(&WorkspaceSummary {
        name,
        path,
        project_count: 0,
        git_account_id: Some(entry.git_account_id),
        created_at: Some(entry.created_at),
        is_archived: Some(false),
        ..WorkspaceSummary::default()
    })
}

/// The workspace's metadata entry, created on the spot for one that predates the side-table. Merged IN PLACE by its callers: replacing it
/// would clobber its account and creation date, re-appending it would rewrite the file even for a no-op.
fn meta_entry<'a>(meta: &'a mut WorkspacesConfig, workspace: &str) -> &'a mut WorkspaceMeta {
    let index = meta.workspaces.iter().position(|w| w.name == workspace).unwrap_or_else(|| {
        meta.workspaces.push(WorkspaceMeta {
            name: workspace.to_owned(),
            git_account_id: None,
            created_at: date::now_iso(),
            is_archived: false,
            archived_projects: Vec::new(),
        });
        meta.workspaces.len() - 1
    });
    &mut meta.workspaces[index]
}

async fn update_workspace(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let workspace = request.param("workspace").to_owned();
    if !is_valid_name(&workspace) {
        return refuse(&reply, 400, "INVALID_NAME", "Invalid workspace name.");
    }
    let root = ctx.resolved.workspaces_dir();
    if resolve_within_workspaces(&join(&[&root, &workspace]), &root).await.is_none() {
        return end(&reply, 404);
    }
    let is_archived = body(&request).get("isArchived").and_then(Value::as_bool);
    let name = workspace.clone();
    mutate_workspaces_meta(&ctx.resolved.workspaces_meta_file, move |meta| {
        let entry = meta_entry(meta, &name);
        if let Some(is_archived) = is_archived {
            entry.is_archived = is_archived;
        }
    })
    .await?;
    match workspaces(&ctx).await?.into_iter().find(|w| w.name == workspace) {
        Some(summary) => answer(&summary),
        None => end(&reply, 404),
    }
}

async fn projects(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let workspace = request.param("workspace");
    if !is_valid_name(workspace) {
        return refuse(&reply, 400, "INVALID_NAME", "Invalid workspace name.");
    }
    // The UI re-lists after a clone lands: a (debounced) secret-files reconcile picks up new clones.
    if let Some(secret_files) = &ctx.services.secret_files {
        secret_files.notify_projects_listed();
    }
    // A box project's stub dir has no .git; its repo fields and box come from its record.
    let projects = list_projects(&ctx.resolved.workspaces_dir(), workspace, &ctx.resolved.workspaces_meta_file).await?;
    match &ctx.services.boxes {
        Some(boxes) => answer(&boxes.projects.decorate(projects)),
        None => answer(&projects),
    }
}

async fn mark_recent(ctx: Rc<ServerContext>, request: Request, _reply: Reply) -> Result<Payload> {
    ctx.mark_recent_project(text(&body(&request), "path")).await;
    // `snapshot`, not `list`: the mark already broadcast the new list, and a liveness sweep here would make one POST emit
    // "recentProjects.changed" twice. The sweep belongs to GET.
    answer(&present(&ctx.services.recent_projects, "snapshot")?.snapshot().await)
}

async fn update_project(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let (workspace, project) = (request.param("workspace").to_owned(), request.param("project").to_owned());
    if !is_valid_name(&workspace) || !is_valid_name(&project) {
        return refuse(&reply, 400, "INVALID_NAME", "Invalid name.");
    }
    let root = ctx.resolved.workspaces_dir();
    let target = join(&[&root, &workspace, &project]);
    if resolve_within_workspaces(&target, &root).await.is_none() {
        return end(&reply, 404);
    }
    let archive = body(&request).get("isArchived").and_then(Value::as_bool);
    let archived_projects = mutate_workspaces_meta(&ctx.resolved.workspaces_meta_file, {
        let (workspace, project) = (workspace.clone(), project.clone());
        move |meta| {
            let entry = meta_entry(meta, &workspace);
            if let Some(archive) = archive {
                entry.archived_projects.retain(|name| *name != project);
                if archive {
                    entry.archived_projects.push(project);
                }
            }
            entry.archived_projects.clone()
        }
    })
    .await?;
    let is_archived = Some(archived_projects.contains(&project));
    answer(&ProjectSummary { name: project, workspace, path: target, is_archived, ..ProjectSummary::default() })
}

async fn create_project(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let workspace = request.param("workspace").to_owned();
    if !is_valid_name(&workspace) {
        return refuse(&reply, 400, "INVALID_NAME", "Invalid workspace name.");
    }
    let body = body(&request);
    let workspace_dir = join(&[&ctx.resolved.workspaces_dir(), &workspace]);
    let meta_file = ctx.resolved.workspaces_meta_file.as_str();

    // A project in a new box: validated, stubbed on the host and set up in the background by the box service; this answers at once.
    if let Some(location) = given(&body, "location").filter(|location| text(location, "kind") != Some("host")) {
        if !is_box_location(location) {
            return refuse(&reply, 400, "BOX_INVALID_REQUEST", "Unknown project location.");
        }
        let Some(boxes) = ctx.services.boxes.clone() else {
            return refuse(&reply, 409, "BOXES_DISABLED", "Ephemeral AI VMs is not available on this daemon.");
        };
        let created = async {
            let git_account_id = workspace_account(meta_file, &workspace).await;
            fs::mkdir(&workspace_dir, MkdirOptions::RECURSIVE).await?;
            let input = CreateBoxProjectInput { workspace: workspace.clone(), workspace_dir: workspace_dir.clone(), body: body.clone(), git_account_id };
            let created = boxes.projects.create(input).await?;
            prune_archived_project(meta_file, &workspace, &created.name).await?;
            Ok(created)
        };
        return match created.await {
            Ok(created) => answer(&created),
            Err(error) => send_box_error(&reply, &error),
        };
    }

    let source = body.get("source");
    if source.is_none_or(|source| source == "empty") {
        return create_empty_project(&ctx, &reply, workspace, &workspace_dir, text(&body, "name").unwrap_or("")).await;
    }

    // Repo modes (clone/create) resolve the git account from the WORKSPACE's. The no-token case is refused by the accounts methods.
    let Some(account_id) = workspace_account(meta_file, &workspace).await.filter(|id| !id.is_empty()) else {
        return refuse(&reply, 400, "NO_GIT_ACCOUNT", "This workspace has no linked git account.");
    };
    let created = match source.and_then(Value::as_str) {
        Some("clone") => clone_project(&ctx, &reply, workspace, &workspace_dir, &account_id, &body).await,
        Some("create") => create_repo_project(&ctx, &reply, workspace, &workspace_dir, &account_id, &body).await,
        _ => return refuse(&reply, 400, "INVALID_REQUEST", "Unknown project source."),
    };
    created.or_else(|error| {
        let status = error.downcast_ref::<AccountError>().map_or(500, |error| error.status);
        refuse(&reply, status, "ACCOUNT_ERROR", error.message())
    })
}

/// The git account the workspace is bound to.
async fn workspace_account(meta_file: &str, workspace: &str) -> Option<String> {
    read_workspaces_meta(meta_file).await.workspaces.into_iter().find(|w| w.name == workspace)?.git_account_id
}

/// Make the directory of the validated name.
async fn create_empty_project(ctx: &ServerContext, reply: &Reply, workspace: String, workspace_dir: &str, name: &str) -> Result<Payload> {
    if !is_valid_name(name) {
        return refuse(reply, 400, "INVALID_NAME", "Invalid name.");
    }
    let path = join(&[workspace_dir, name]);
    let meta_file = &ctx.resolved.workspaces_meta_file;
    // `mkdir -p` succeeds on an existing dir, so a name that collides with a populated project would silently "create" it, and the client's
    // next step is to type a scaffolder into a terminal there. An existing EMPTY dir is fine (re-creating an abandoned shell of a project).
    let is_free = match fs::readdir(&path).await {
        Ok(occupants) => occupants.is_empty(),
        Err(error) => error.code() == Some("ENOENT"),
    };
    if !is_free {
        // "That name is taken" is unhelpable advice when the taker is an archived project, hidden from the sidebar: name the one action
        // that resolves it (re-creating the name deliberately does not un-archive).
        let meta = read_workspaces_meta(meta_file).await;
        let archived = meta.workspaces.iter().find(|w| w.name == workspace).is_some_and(|w| w.archived_projects.iter().any(|project| project == name));
        let message = if archived {
            format!("\"{name}\" is an archived project — restore it from the Archived panel.")
        } else {
            format!("\"{name}\" already exists and is not empty.")
        };
        return refuse(reply, 409, "DIRECTORY_NOT_EMPTY", &message);
    }
    fs::mkdir(&path, MkdirOptions::RECURSIVE).await?;
    // The name may still be in `archived_projects` (hence invisible in the sidebar): prune it, or the "created" project would never show up.
    prune_archived_project(meta_file, &workspace, name).await?;
    answer(&ProjectSummary { name: name.to_owned(), workspace, path, is_archived: Some(false), ..ProjectSummary::default() })
}

async fn clone_project(ctx: &ServerContext, reply: &Reply, workspace: String, workspace_dir: &str, account_id: &str, body: &Value) -> Result<Payload> {
    let Some(url) = text(body, "url").filter(|url| !str16::trim(url).is_empty()) else {
        return refuse(reply, 400, "INVALID_URL", "A repository URL is required.");
    };
    // Provider-aware parse + clone (SSH preferred, HTTPS fallback) lives in the service, which also owns the already-exists check (it knows
    // the final dir name once the URL is resolved).
    let preferred_name = text(body, "name");
    if body.get("name").is_some() && !is_valid_name(preferred_name.unwrap_or("")) {
        return refuse(reply, 400, "INVALID_NAME", "Invalid name.");
    }
    let r#ref = body.get("ref");
    if let Some(problem) = r#ref.and_then(clone_ref_problem) {
        return refuse(reply, 400, "INVALID_REF", &problem);
    }
    fs::mkdir(workspace_dir, MkdirOptions::RECURSIVE).await?;
    let options = CloneOptions {
        r#ref: r#ref.and_then(Value::as_str).map(str::to_owned),
        // Only an automated caller (a workflow's temporary project) gets the 10-minute ceiling and the prompt-free env; the New Project
        // dialog's clone is unbounded.
        unattended: body.get("unattended") == Some(&Value::Bool(true)),
        ..CloneOptions::default()
    };
    let cloned = present(&ctx.services.accounts, "cloneFromInput")?.clone_from_input(account_id, url, preferred_name, workspace_dir, &options).await?;
    // A stale archived name (dir removed outside orquester) would hide the fresh clone.
    prune_archived_project(&ctx.resolved.workspaces_meta_file, &workspace, &cloned.name).await?;
    // A clone of a repo with a secret-files vault gets its files before this answers (never fails).
    let path = join(&[workspace_dir, &cloned.name]);
    if let Some(secret_files) = &ctx.services.secret_files {
        secret_files.notify_project_created(&path).await;
    }
    let clone = Some(clone_outcome(cloned.result));
    answer(&ProjectSummary { name: cloned.name, workspace, path, is_archived: Some(false), clone, ..ProjectSummary::default() })
}

fn clone_outcome(result: CloneResult) -> ProjectCloneOutcome {
    let transport = if result.transport.as_str() == "ssh" { ProjectCloneTransport::Ssh } else { ProjectCloneTransport::Https };
    ProjectCloneOutcome { transport, notice: result.notice.filter(|notice| !notice.is_empty()) }
}

/// Make the repo (REST), then clone it over the transport the account can actually authenticate on (SSH, or HTTPS while a DC key upload is
/// still pending).
async fn create_repo_project(
    ctx: &ServerContext,
    reply: &Reply,
    workspace: String,
    workspace_dir: &str,
    account_id: &str,
    body: &Value,
) -> Result<Payload> {
    let name = text(body, "name").unwrap_or("");
    if !is_valid_name(name) {
        return refuse(reply, 400, "INVALID_NAME", "Invalid name.");
    }
    let path = join(&[workspace_dir, name]);
    if fs::sync::exists(&path) {
        return refuse(reply, 409, "ALREADY_EXISTS", &format!("\"{name}\" already exists."));
    }
    let accounts = present(&ctx.services.accounts, "createRepo")?;
    let repo = accounts
        .create_repo(
            account_id,
            &CreateRepoOpts {
                owner: body.get("owner").map_or_else(|| "undefined".to_owned(), json::string),
                name: name.to_owned(),
                // Only an explicit "public" makes the code public.
                visibility: if text(body, "visibility") == Some("public") { RepoVisibility::Public } else { RepoVisibility::Private },
                description: filled(body, "description").map(str::to_owned),
            },
        )
        .await?;
    fs::mkdir(workspace_dir, MkdirOptions::RECURSIVE).await?;
    let clone = accounts.clone_created_repo(account_id, &CreatedRepo::from(&repo), name, workspace_dir).await?;
    prune_archived_project(&ctx.resolved.workspaces_meta_file, &workspace, name).await?;
    if let Some(secret_files) = &ctx.services.secret_files {
        secret_files.notify_project_created(&path).await;
    }
    let clone = Some(clone_outcome(clone));
    answer(&ProjectSummary { name: name.to_owned(), workspace, path, is_archived: Some(false), clone, ..ProjectSummary::default() })
}

async fn delete_project(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let (workspace, project) = (request.param("workspace"), request.param("project"));
    if !is_valid_name(workspace) || !is_valid_name(project) {
        return refuse(&reply, 400, "INVALID_NAME", "Invalid name.");
    }
    let root = ctx.resolved.workspaces_dir();
    let target = join(&[&root, workspace, project]);
    // Gone, outside the workspaces root, or a link the lists hide (removing its realpath would erase another project): 404 (don't leak which).
    let Some(safe) = resolve_within_workspaces(&target, &root).await else { return end(&reply, 404) };
    if is_symlink(&join(&[&root, workspace])).await || is_symlink(&target).await {
        return end(&reply, 404);
    }
    let services = &ctx.services;

    // A box project's box is destroyed (and confirmed gone) before anything is removed; a failed destroy keeps the project.
    if let Some(boxes) = &services.boxes
        && let Err(error) = boxes.projects.before_delete(&target).await
    {
        return send_box_error(&reply, &error);
    }

    // Against `target` (the plain join), not `safe`: sessions store the raw client-sent join path, so under a symlinked workspaces root the
    // realpath would match none, and the dir would be removed while sessions keep running.
    present(&services.sessions, "closeByProjectPrefix")?.close_by_project_prefix(&target);
    // This project's browser tabs (which kills its Chromium too) and its desktops.
    present(&services.browsers, "closeForProject")?.close_for_project(&[&target, &safe]).await?;
    present(&services.desktops, "closeForProject")?.close_for_project(&safe).await;
    fs::rm(&safe, RmOptions::RECURSIVE_FORCE).await?;
    // Only now that the directory is gone: its to-do lists (their key is the raw join path) and its folder-scoped saved prompts. Shared
    // repository prompts survive deleting a checkout. A failed rm must not leave the project on disk with its data deleted.
    present(&services.todos, "deleteByProjectPath")?.delete_by_project_path(&target).await;
    present(&services.saved_prompts, "deleteForProject")?.delete_for_project(&target).await;
    // The destroyed box's record stays (month totals) but no longer owns the path.
    if let Some(boxes) = &services.boxes
        && let Err(error) = boxes.projects.after_delete(&target).await
    {
        console::error(&format!("Failed to unlink the project's box record {error:?}"));
    }
    // So a recreated same-name project starts fresh. Non-fatal: the directory is already gone, so a corrupt workspaces.json must not turn a
    // delete that succeeded into a 500; the stale flag is pruned on the next create of the same name.
    if let Err(error) = prune_archived_project(&ctx.resolved.workspaces_meta_file, workspace, project).await {
        console::error(&format!("Failed to prune archived project from workspaces meta {error:?}"));
    }
    end(&reply, 204)
}

async fn delete_workspace(ctx: Rc<ServerContext>, request: Request, reply: Reply) -> Result<Payload> {
    let workspace = request.param("workspace").to_owned();
    if !is_valid_name(&workspace) {
        return refuse(&reply, 400, "INVALID_NAME", "Invalid workspace name.");
    }
    let root = ctx.resolved.workspaces_dir();
    let target = join(&[&root, &workspace]);
    let Some(safe) = resolve_within_workspaces(&target, &root).await else { return end(&reply, 404) };
    // A link is refused as for a project: the lists hide it, and its realpath is another workspace.
    if is_symlink(&target).await {
        return end(&reply, 404);
    }
    let services = &ctx.services;

    // Every box project's box in it is destroyed (and confirmed gone) first; any failure keeps the workspace.
    if let Some(boxes) = &services.boxes
        && let Err(error) = boxes.projects.before_workspace_delete(&target).await
    {
        return send_box_error(&reply, &error);
    }

    // Every session, browser tab and desktop under it. Against `target`, as for a project.
    present(&services.sessions, "closeByProjectPrefix")?.close_by_project_prefix(&target);
    present(&services.browsers, "closeForProject")?.close_for_project(&[&target, &safe]).await?;
    present(&services.desktops, "closeForProject")?.close_for_project(&safe).await;
    // The git includeIf binding goes BEFORE the tree: rebuilding its matcher realpaths the dir, so it must still exist.
    present(&services.accounts, "unbindWorkspace")?.unbind_workspace(&target).await;
    fs::rm(&safe, RmOptions::RECURSIVE_FORCE).await?;
    ctx.workspaces_changed();
    // Only now that the tree is gone: the workspace's own to-do lists, those of every project inside it, and the saved prompts that have
    // only folder scope there.
    present(&services.todos, "deleteByWorkspace")?.delete_by_workspace(&workspace, &target).await;
    present(&services.saved_prompts, "deleteForWorkspace")?.delete_for_workspace(&target).await;
    if let Some(boxes) = &services.boxes
        && let Err(error) = boxes.projects.after_workspace_delete(&target).await
    {
        console::error(&format!("Failed to unlink the workspace's box records {error:?}"));
    }
    // Non-fatal, as for a project.
    let pruned = mutate_workspaces_meta(&ctx.resolved.workspaces_meta_file, move |meta| meta.workspaces.retain(|w| w.name != workspace)).await;
    if let Err(error) = pruned {
        console::error(&format!("Failed to prune workspace from workspaces meta {error:?}"));
    }
    end(&reply, 204)
}
