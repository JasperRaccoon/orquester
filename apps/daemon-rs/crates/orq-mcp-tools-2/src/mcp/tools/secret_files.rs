//! Port of apps/daemon/src/mcp/tools/secret-files.ts
//!
//! Catalog family module `secret-files` (spec docs/superpowers/specs/2026-10-19-secret-files-plugin-design.md §8):
//! `secret_files_status` (read; chat and external) and `push_secret_files` (Admin, chat only, never grantable).
//!
//! Both are in-process clients of the daemon's secret-files routes (`secret_files_routes`) through `DaemonApi` only. A vault is
//! `(workspace, repo_key)`: the project's workspace and its `ProjectSummary::repo_key` (the workspace's project listing). Nothing here
//! ever carries a secret VALUE: the routes answer paths, opaque versions, states and key-name compares, and every view below copies
//! only those fields (never a whole route body), so a value a route sent by mistake still stops here.
//!
//! `push_secret_files` pushes from the chat's OWN project only. Its card names the repo, the source clone, each file's
//! added/removed/changed variable names (line counts for non-KEY=VALUE files) and the other clones the push overwrites. The card pins
//! each file's vault version, its compare and the opaque `content_token` of the clone copy it compared; `run` re-reads them and refuses
//! `PREVIEW_STALE` on a change, then pushes exactly the previewed files with the chat's principal (the daemon records the agent's
//! thread) and `expect` = the pinned tokens, so the daemon itself refuses (409 CONTENT_CHANGED, nothing pushed) a copy edited between
//! that re-read and the push.
use super::workflow_preview::agent_label;
use super::{caution, fields, row, set, titled_text};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AdminFamily, ApprovalPreviewChange, ApprovalPreviewChangeKind, ApprovalPreviewSection, SECRET_FILE_PATH_MAX, SECRET_FILES_MAX_PER_VAULT,
    SECRET_FILES_PLUGIN_ID, SecretFileState, SecretFileUpdatedByKind, SecretFilesClone, SecretFilesCloneRequest, SecretVaultDetail, ToolsetId, plugin_routes,
    secret_files_routes,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error, expect_ok};
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, MAX_RESULT_BYTES, clip_text, result_bytes};
use orq_mcp_2::mcp::addressing::{ProjectRef, resolve_project};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallContext, DESTRUCTIVE, OrquesterTool, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, Tier, ToolCaller,
    ToolResultKind, ToolSpec, define_tool,
};
use rt::Result;
use rt::json::{self, Map, Value};
use rt::path::basename;
use rt::uri::encode_uri_component;
use serde::{Deserialize, Serialize};
use std::rc::Rc;
use zod::z;

/// A variable name or path as a result or a card shows it, at most.
const MAX_NAME_CHARS: i64 = 200;

rt::string_enum! {
    /// [`CompareView::Missing`]: which copy does not exist.
    pub enum CompareMissingIn { Clone = "clone", Vault = "vault" }
}

/// A compare as a result or card shows it: names and counts only, picked field by field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "lowercase", rename_all_fields = "camelCase")]
pub enum CompareView {
    Env {
        added: Vec<String>,
        removed: Vec<String>,
        changed: Vec<String>,
        unchanged: i64,
    },
    /// The counts as the daemon sent them (0 for anything but a finite number).
    Lines {
        lines_added: f64,
        lines_removed: f64,
    },
    Missing {
        missing_in: CompareMissingIn,
    },
}

fn tool_error(code: &str, message: impl Into<String>) -> rt::Error {
    ToolError::new(code, message).into()
}

// Reads (`DaemonApi` only)

struct Target {
    workspace: String,
    name: String,
    /// `<workspace>/<project>`.
    label: String,
    path: String,
}

/// The project a status call reads: the named one, else the chat caller's own; an external caller must name one.
async fn status_target(project: Option<&str>, ctx: &ScopeContext) -> Result<Target> {
    if let Some(project) = project {
        return Ok(named(resolve_project(&*ctx.api, project, ctx.caller.thread()).await?));
    }
    if let Some(own) = own_project_name(&ctx.caller) {
        return Ok(named(resolve_project(&*ctx.api, &own, None).await?));
    }
    Err(if ctx.caller.is_external() {
        tool_error("INVALID_ARGUMENT", "project is required: an absolute path or \"<workspace>/<project>\".")
    } else {
        tool_error("PROJECT_NOT_FOUND", "This chat has no project: pass project (list_projects).")
    })
}

fn named(r#ref: ProjectRef) -> Target {
    // `resolve_project` only answers a project with both names.
    let (workspace, name) = (r#ref.workspace.unwrap_or_default(), r#ref.name.unwrap_or_default());
    Target { label: format!("{workspace}/{name}"), workspace, name, path: r#ref.path }
}

/// The chat caller's own project as `<workspace>/<project>`, or `None` (external, or a chat with no project).
fn own_project_name(caller: &ToolCaller) -> Option<String> {
    let caller = caller.thread().filter(|caller| !caller.project_path.is_empty())?;
    Some(format!("{}/{}", caller.workspace, basename(&caller.project_path)))
}

/// A project's repository, of its row in its workspace's listing.
struct Repo {
    key: Option<String>,
    name: Option<String>,
}

async fn project_repo(api: &dyn DaemonApi, target: &Target) -> Result<Repo> {
    let path = format!("/api/workspaces/{}/projects", encode_uri_component(&target.workspace));
    let projects: Value = expect_ok(api.request(DaemonMethod::Get, &path, DaemonRequestOptions::default()).await?)?;
    let mut rows = projects.as_array().into_iter().flatten();
    let Some(found) = rows.find(|project| json::get_str(project, &["name"]) == Some(&target.name)) else {
        let message = format!("No project {}. Use list_projects.", clip_text(&target.label, MAX_ECHO_CHARS));
        return Err(tool_error("PROJECT_NOT_FOUND", message));
    };
    let text = |key| json::non_empty(json::get_str(found, &[key])).map(str::to_owned);
    Ok(Repo { key: text("repoKey"), name: text("repoName") })
}

/// The repo's vault in the workspace, or `None` when there is none.
async fn read_vault(api: &dyn DaemonApi, workspace: &str, repo_key: &str) -> Result<Option<SecretVaultDetail>> {
    let query = [("workspace".to_owned(), workspace.to_owned()), ("repoKey".to_owned(), repo_key.to_owned())].into();
    let mut res = api.request(DaemonMethod::Get, secret_files_routes::VAULT, DaemonRequestOptions { query: Some(query), ..Default::default() }).await?;
    if res.status == 404 && json::get_str(&res.body, &["code"]) == Some("VAULT_NOT_FOUND") {
        return Ok(None);
    }
    if res.status >= 400 {
        return Err(daemon_error(&res, None).into());
    }
    json::from_value(res.body.get_mut("vault").map(Value::take).unwrap_or_default())
}

/// Whether the Secret files plugin is on; `None` when the plugin list could not be read.
async fn plugin_enabled(api: &dyn DaemonApi) -> Result<Option<bool>> {
    let res = api.request(DaemonMethod::Get, plugin_routes::LIST, DaemonRequestOptions::default()).await?;
    if res.status >= 400 {
        return Ok(None);
    }
    let mut plugins = json::get_array(&res.body, &["plugins"]).into_iter().flatten();
    let plugin = plugins.find(|plugin| json::get_str(plugin, &["id"]) == Some(SECRET_FILES_PLUGIN_ID));
    Ok(plugin.map(|plugin| json::get_bool(plugin, &["enabled"]) == Some(true)))
}

fn name_of(key: &str) -> String {
    clip_text(key, MAX_NAME_CHARS)
}

fn compare_view(compare: &Value) -> CompareView {
    let count = |key| json::get_num(compare, &[key]).filter(|count| count.is_finite()).unwrap_or(0.0);
    match json::get_str(compare, &["format"]) {
        Some("env") => {
            let keys = || json::get_array(compare, &["keys"]).into_iter().flatten();
            let of = |change: &'static str| keys().filter(move |entry| json::get_str(entry, &["change"]) == Some(change));
            let names = |change| of(change).map(|entry| name_of(&entry.get("key").map_or_else(|| "undefined".to_owned(), json::string))).collect();
            CompareView::Env { added: names("added"), removed: names("removed"), changed: names("changed"), unchanged: of("same").count() as i64 }
        }
        Some("lines") => CompareView::Lines { lines_added: count("linesAdded"), lines_removed: count("linesRemoved") },
        _ => CompareView::Missing {
            missing_in: if json::get_str(compare, &["side"]) == Some("left") { CompareMissingIn::Clone } else { CompareMissingIn::Vault },
        },
    }
}

/// An opaque content token as the daemon sent it (a string of sane length), else `None`.
fn token_of(value: Option<&str>) -> Option<String> {
    json::non_empty(value).filter(|token| rt::str16::len(token) <= 200).map(str::to_owned)
}

/// A clone's copy of a file against the vault's, or why it could not be read.
enum Compared {
    Compare {
        compare: CompareView,
        /// The compared copy's content token (host use only: pins and `expect`, never shown).
        content_token: Option<String>,
    },
    Error(String),
}

/// The clone's copy of `path` against the vault's (clone = left). A refusal is an answer, never an error.
async fn read_compare(api: &dyn DaemonApi, vault: &SecretVaultDetail, clone: &SecretFilesClone, path: &str) -> Result<Compared> {
    let query = [("workspace", vault.workspace.as_str()), ("repoKey", &vault.repo_key), ("projectPath", &clone.project_path), ("path", path)];
    let query = query.into_iter().map(|(key, value)| (key.to_owned(), value.to_owned())).collect();
    let res = api.request(DaemonMethod::Get, secret_files_routes::COMPARE, DaemonRequestOptions { query: Some(query), ..Default::default() }).await?;
    if res.status >= 400 {
        let error = daemon_error(&res, None);
        return Ok(Compared::Error(format!("{}: {}", error.code, error.message)));
    }
    Ok(match res.body.get("compare").filter(|compare| json::truthy(compare)) {
        None => Compared::Error("The daemon answered no compare.".to_owned()),
        Some(compare) => {
            Compared::Compare { compare: compare_view(compare), content_token: token_of(json::get_str(&res.body, &["contentToken"])) }
        }
    })
}

fn clone_label(vault: &SecretVaultDetail, clone: &SecretFilesClone) -> String {
    format!("{}/{}", vault.workspace, clone.project_name)
}

fn state_of(clone: &SecretFilesClone, path: &str) -> Option<SecretFileState> {
    clone.files.iter().find(|file| file.path == path).map(|file| file.state)
}

/// Where the vault's clone for a project of its workspace is in its list.
fn clone_of(vault: &SecretVaultDetail, workspace: &str, name: &str) -> Option<usize> {
    if workspace == vault.workspace { vault.clones.iter().position(|clone| clone.project_name == name) } else { None }
}

// secret_files_status

/// States the compare is read for: the clone holds a copy that differs from the vault's current one.
const COMPARED: &[SecretFileState] = &[SecretFileState::Modified, SecretFileState::Outdated];

/// `{ path, state }`, the row every file list is made of.
fn file_row(path: &str, state: impl Serialize) -> Map<String, Value> {
    let mut row = Map::new();
    set(&mut row, "path", name_of(path));
    set(&mut row, "state", state);
    row
}

fn clone_view(vault: &SecretVaultDetail, clone: &SecretFilesClone, current: bool) -> Map<String, Value> {
    let mut view = Map::new();
    set(&mut view, "project", clone_label(vault, clone));
    if current {
        set(&mut view, "current", true);
    }
    set(&mut view, "needsAttention", clone.needs_attention);
    let files = clone.files.iter().map(|file| {
        let mut row = file_row(&file.path, file.state);
        if let Some(refusal) = &file.refusal {
            set(&mut row, "refusal", refusal);
        }
        row
    });
    set(&mut view, "files", files.collect::<Vec<_>>());
    view
}

fn vault_view(vault: &SecretVaultDetail) -> Map<String, Value> {
    let mut view = Map::new();
    set(&mut view, "fileCount", vault.file_count);
    set(&mut view, "clonesNeedingAttention", vault.clones_needing_attention);
    set(&mut view, "updatedAt", &vault.updated_at);
    let files = vault.files.iter().map(|file| {
        let by = &file.updated_by;
        let mut updated_by = Map::new();
        set(&mut updated_by, "kind", if by.kind == SecretFileUpdatedByKind::Agent { "agent" } else { "user" });
        if let Some(thread_id) = json::non_empty(by.thread_id.as_deref()) {
            set(&mut updated_by, "threadId", thread_id);
        }
        if let Some(project) = json::non_empty(by.project_name.as_deref()) {
            set(&mut updated_by, "fromProject", format!("{}/{project}", vault.workspace));
        }
        let mut row = Map::new();
        set(&mut row, "path", name_of(&file.path));
        set(&mut row, "updatedAt", &file.updated_at);
        set(&mut row, "updatedBy", updated_by);
        row
    });
    set(&mut view, "files", files.collect::<Vec<_>>());
    if !vault.candidates.is_empty() {
        set(&mut view, "newCandidates", vault.candidates.iter().map(|path| name_of(path)).collect::<Vec<_>>());
    }
    view
}

/// `result[key][…][list]`'s rows.
fn rows_mut<'v>(value: Option<&'v mut Value>) -> impl Iterator<Item = &'v mut Map<String, Value>> {
    value.and_then(Value::as_array_mut).into_iter().flatten().filter_map(Value::as_object_mut)
}

/// A result over the cap drops the compares' name lists (counts stay), then the clones' synced rows.
fn fit_status(mut result: Map<String, Value>) -> Map<String, Value> {
    if result_bytes(&result) <= MAX_RESULT_BYTES {
        return result;
    }
    if let Some(compare) = result.get_mut("compare") {
        for file in rows_mut(compare.get_mut("files")) {
            let Some(names) = file.get("compare").filter(|compare| json::get_str(compare, &["format"]) == Some("env")) else { continue };
            let count = |key| json::get_array(names, &[key]).map_or(0, Vec::len);
            let mut counts = Map::new();
            set(&mut counts, "format", "env");
            set(&mut counts, "addedCount", count("added"));
            set(&mut counts, "removedCount", count("removed"));
            set(&mut counts, "changedCount", count("changed"));
            set(&mut counts, "unchanged", names.get("unchanged"));
            set(file, "compare", counts);
        }
        set(&mut result, "truncated", true);
    }
    if result_bytes(&result) <= MAX_RESULT_BYTES {
        return result;
    }
    for clone in rows_mut(result.get_mut("clones")) {
        let Some(files) = clone.get_mut("files").and_then(Value::as_array_mut) else { continue };
        let before = files.len();
        files.retain(|file| json::get_str(file, &["state"]) != Some("synced"));
        let synced = before - files.len();
        if synced > 0 {
            set(clone, "syncedFiles", synced);
        }
    }
    set(&mut result, "truncated", true);
    result
}

#[derive(Deserialize)]
struct StatusArgs {
    project: Option<String>,
}

fn secret_files_status() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "secret_files_status".to_owned(),
        title: "Secret files status".to_owned(),
        description: "The Secret files vault of a project's repo in its workspace: the managed files (.env and others), every clone's state per file (synced, outdated, modified, deleted, missing, refused), and for your project which variable names differ from the vault. Names only: never a value.".to_owned(),
        input: z::shape([("project", z::string().min(1).optional().describe("Path or workspace/project."))]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::SecretFiles,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: StatusArgs, ctx: ScopeContext| {
        let target = status_target(args.project.as_deref(), &ctx).await?;
        Ok(ScopeClaim { projects: vec![target.path], reads: ScopeReads::Metadata, ..Default::default() })
    };
    let tool = OrquesterTool::new(spec, scope, run_status)
        .with_chat_note("project defaults to this chat's. A modified file can be pushed to the vault and every clone with push_secret_files.");
    define_tool(tool)
}

async fn run_status(args: StatusArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let target = status_target(args.project.as_deref(), &ctx).await?;
    let (repo, enabled) = futures::try_join!(project_repo(api, &target), plugin_enabled(api))?;
    let off = if enabled == Some(false) { " The Secret files plugin is off: the user turns it on in Settings → Plugins." } else { "" };
    let mut result = Map::new();
    set(&mut result, "project", &target.label);
    let Some(repo_key) = &repo.key else {
        set(&mut result, "repoKey", Value::Null);
        if let Some(enabled) = enabled {
            set(&mut result, "pluginEnabled", enabled);
        }
        set(&mut result, "vault", Value::Null);
        set(&mut result, "note", format!("{} has no git origin remote, so it belongs to no repo and has no secret-files vault.{off}", target.label));
        return Ok(result);
    };
    let vault = read_vault(api, &target.workspace, repo_key).await?;
    set(&mut result, "workspace", &target.workspace);
    set(&mut result, "repoKey", repo_key);
    if let Some(name) = &repo.name {
        set(&mut result, "repoName", name);
    }
    if let Some(enabled) = enabled {
        set(&mut result, "pluginEnabled", enabled);
    }
    let Some(vault) = vault else {
        let next = if off.is_empty() { " The user sets one up from the repo's \"Secret files…\" dialog." } else { off };
        set(&mut result, "vault", Value::Null);
        set(&mut result, "note", format!("The repo {repo_key} has no secret-files vault in workspace {}.{next}", target.workspace));
        return Ok(result);
    };
    // The compare is for the caller's own project (a chat's), or the project an external caller named.
    let focus_name = own_project_name(&ctx.caller);
    let (workspace, name) = focus_name.as_deref().and_then(|focus| focus.split_once('/')).unwrap_or((&target.workspace, &target.name));
    let focus = clone_of(&vault, workspace, name);
    set(&mut result, "vault", vault_view(&vault));
    let clones = vault.clones.iter().enumerate().map(|(index, clone)| clone_view(&vault, clone, Some(index) == focus));
    set(&mut result, "clones", clones.collect::<Vec<_>>());
    let mut note = None;
    if let Some(clone) = focus.map(|index| &vault.clones[index]) {
        let files: Vec<_> = clone.files.iter().filter(|file| COMPARED.contains(&file.state)).collect();
        let compares = futures::future::try_join_all(files.iter().map(|file| read_compare(api, &vault, clone, &file.path))).await?;
        let rows = files.iter().zip(compares).map(|(file, compared)| {
            let mut row = file_row(&file.path, file.state);
            match compared {
                Compared::Error(error) => set(&mut row, "error", error),
                Compared::Compare { compare, .. } => set(&mut row, "compare", compare),
            }
            row
        });
        let mut compare = Map::new();
        set(&mut compare, "project", clone_label(&vault, clone));
        set(&mut compare, "against", "the vault's current version (added = only in this clone)");
        set(&mut compare, "files", rows.collect::<Vec<_>>());
        set(&mut result, "compare", compare);
    } else if let Some(focus) = &focus_name {
        note = Some(format!("This chat's project {focus} is not a clone of {repo_key} in workspace {}.", vault.workspace));
    }
    if enabled == Some(false) {
        let before = note.map(|note| format!("{note} ")).unwrap_or_default();
        note = Some(format!("{before}The Secret files plugin is off: nothing is synced until the user turns it on."));
    }
    if let Some(note) = note {
        set(&mut result, "note", note);
    }
    Ok(fit_status(result))
}

// push_secret_files

/// States whose clones a push updates: their copy is (or would be) the vault's.
const UPDATED_BY_PUSH: &[SecretFileState] = &[SecretFileState::Synced, SecretFileState::Outdated, SecretFileState::Missing];

/// Another clone, and pushed files with its state of each now.
struct CloneFiles {
    clone: SecretFilesClone,
    files: Vec<(String, SecretFileState)>,
}

struct PushPlan {
    own: Target,
    repo_key: String,
    repo_name: Option<String>,
    vault: SecretVaultDetail,
    clone: SecretFilesClone,
    /// The files pushed: requested (or all) and `modified` in the chat's clone.
    files: Vec<String>,
    /// Requested files that are not modified there (left alone): the state, or `unmanaged`.
    skipped: Vec<(String, &'static str)>,
    /// Per other clone, the pushed files it receives (with its state now).
    updates: Vec<CloneFiles>,
    /// Per other clone, the pushed files it keeps flagged (its copy differs or is refused).
    flagged: Vec<CloneFiles>,
}

/// What a push would do now, or a refusal before any card.
async fn push_plan(files: Option<&[String]>, ctx: &ScopeContext) -> Result<PushPlan> {
    let api = &*ctx.api;
    let Some(own_name) = own_project_name(&ctx.caller) else {
        return Err(tool_error("PROJECT_NOT_FOUND", "This chat has no project: secret files are pushed from the chat's own project only."));
    };
    let own = named(resolve_project(api, &own_name, None).await?);
    let repo = project_repo(api, &own).await?;
    let Some(repo_key) = repo.key else {
        return Err(tool_error("VAULT_NOT_FOUND", format!("{} has no git origin remote, so it has no secret-files vault.", own.label)));
    };
    let (vault, enabled) = futures::try_join!(read_vault(api, &own.workspace, &repo_key), plugin_enabled(api))?;
    if enabled == Some(false) {
        return Err(tool_error("SECRET_FILES_DISABLED", "The Secret files plugin is off: ask the user to turn it on in Settings → Plugins."));
    }
    let Some(vault) = vault else {
        let message = format!(
            "The repo {repo_key} has no secret-files vault in workspace {}: ask the user to set one up from the repo's \"Secret files…\" dialog.",
            own.workspace
        );
        return Err(tool_error("VAULT_NOT_FOUND", message));
    };
    let Some(own_index) = clone_of(&vault, &own.workspace, &own.name) else {
        return Err(tool_error("INVALID_CLONE", format!("{} is not one of the vault's clones (an archived project is not synced).", own.label)));
    };
    let clone = vault.clones[own_index].clone();
    let requested: IndexSet<&String> = match files {
        Some(files) => files.iter().collect(),
        None => clone.files.iter().map(|file| &file.path).collect(),
    };
    let is_managed = |path: &str| vault.files.iter().any(|file| file.path == path);
    let unmanaged: Vec<String> = requested.iter().filter(|path| !is_managed(path)).map(|path| format!("\"{}\"", clip_text(path, MAX_ECHO_CHARS))).collect();
    if files.is_some() && !unmanaged.is_empty() {
        let message = format!("Not managed by the vault: {}. secret_files_status lists its files.", unmanaged.join(", "));
        return Err(tool_error("FILE_NOT_MANAGED", message));
    }
    let (pushed, left): (Vec<&String>, Vec<&String>) = requested.into_iter().partition(|path| state_of(&clone, path) == Some(SecretFileState::Modified));
    if pushed.is_empty() {
        let what = if files.is_some() { "None of the requested files is" } else { "No file is" };
        let message = format!("{what} modified in {}: nothing to push. secret_files_status shows each file's state.", own.label);
        return Err(tool_error("NOTHING_TO_PUSH", message));
    }
    let skipped = if files.is_some() { left } else { vec![] };
    let skipped = skipped.into_iter().map(|path| (path.clone(), state_of(&clone, path).map_or("unmanaged", |state| state.as_str()))).collect();
    let files: Vec<String> = pushed.into_iter().cloned().collect();
    let (mut updates, mut flagged) = (vec![], vec![]);
    for (_, other) in vault.clones.iter().enumerate().filter(|(index, _)| *index != own_index) {
        let rows = files.iter().filter_map(|path| Some((path.clone(), state_of(other, path)?)));
        let (receives, keeps): (Vec<_>, Vec<_>) = rows.partition(|(_, state)| UPDATED_BY_PUSH.contains(state));
        if !receives.is_empty() {
            updates.push(CloneFiles { clone: other.clone(), files: receives });
        }
        if !keeps.is_empty() {
            flagged.push(CloneFiles { clone: other.clone(), files: keeps });
        }
    }
    Ok(PushPlan { own, repo_key, repo_name: repo.name, vault, clone, files, skipped, updates, flagged })
}

/// Each pushed file's compare against the vault, in the order of [`PushPlan::files`].
async fn plan_compares(api: &dyn DaemonApi, plan: &PushPlan) -> Result<Vec<Compared>> {
    futures::future::try_join_all(plan.files.iter().map(|path| read_compare(api, &plan.vault, &plan.clone, path))).await
}

/// Each pushed file's content token: the compared copy's, else the vault detail's (absent from older daemons).
fn plan_tokens(plan: &PushPlan, compares: &[Compared]) -> IndexMap<String, String> {
    let token = |(path, compared): (&String, &Compared)| {
        let compared = match compared {
            Compared::Compare { content_token, .. } => content_token.clone(),
            Compared::Error(_) => None,
        };
        let listed = || token_of(plan.clone.files.iter().find(|file| file.path == *path)?.content_token.as_deref());
        Some((path.clone(), compared.or_else(listed)?))
    };
    plan.files.iter().zip(compares).filter_map(token).collect()
}

/// The pins a card freezes: the pushed list, each file's vault version, its compare and its clone copy's content token.
fn plan_pins(plan: &PushPlan, compares: &[Compared]) -> IndexMap<String, String> {
    let mut pins = IndexMap::from([("files".to_owned(), json::stringify(&plan.files))]);
    let mut tokens = plan_tokens(plan, compares);
    for path in &plan.files {
        let version = plan.vault.files.iter().find(|file| file.path == *path).map(|file| file.version.clone());
        pins.insert(format!("vault:{path}"), version.unwrap_or_default());
    }
    for (path, compared) in plan.files.iter().zip(compares) {
        let shown = match compared {
            Compared::Compare { compare, .. } => json::stringify(compare),
            Compared::Error(_) => "null".to_owned(),
        };
        pins.insert(format!("compare:{path}"), shown);
    }
    for path in &plan.files {
        pins.insert(format!("content:{path}"), tokens.swap_remove(path).unwrap_or_default());
    }
    pins
}

const fn describe_state(state: SecretFileState) -> &'static str {
    match state {
        SecretFileState::Missing => "added",
        SecretFileState::Outdated => "outdated, updated",
        _ => "overwritten",
    }
}

/// `<path> (<words>), …`
fn files_text<'f>(files: impl IntoIterator<Item = (&'f String, &'f str)>) -> String {
    files.into_iter().map(|(path, words)| format!("{} ({words})", name_of(path))).collect::<Vec<_>>().join(", ")
}

fn compare_section(path: &str, compared: &Compared) -> ApprovalPreviewSection {
    let path = name_of(path);
    let compare = match compared {
        Compared::Error(error) => return titled_text(path, format!("The compare could not be read ({error}).")),
        Compared::Compare { compare, .. } => compare,
    };
    match compare {
        CompareView::Env { added, removed, changed, unchanged } => {
            use ApprovalPreviewChangeKind::{Added, Changed, Removed};
            let kinds = [(added, Added, "only in this clone"), (removed, Removed, "only in the vault"), (changed, Changed, "value differs")];
            let mut items = vec![];
            for (keys, change, detail) in kinds {
                items.extend(keys.iter().map(|key| ApprovalPreviewChange { label: key.clone(), change, detail: Some(detail.to_owned()) }));
            }
            if items.is_empty() {
                return titled_text(path, "No variable differs from the vault (only formatting or comments).");
            }
            ApprovalPreviewSection::Changes { title: format!("{path} — variables vs the vault (names only; {unchanged} unchanged)"), items }
        }
        CompareView::Lines { lines_added, lines_removed } => {
            let (added, removed) = (rt::num::to_string(*lines_added), rt::num::to_string(*lines_removed));
            titled_text(path, format!("{added} line(s) added, {removed} removed vs the vault (not a KEY=VALUE file: line counts only)."))
        }
        CompareView::Missing { missing_in } => {
            titled_text(path, if *missing_in == CompareMissingIn::Vault { "The vault has no copy yet." } else { "This clone has no copy." })
        }
    }
}

fn push_preview(plan: &PushPlan, compares: &[Compared], caller: &ToolCaller) -> ApprovalPreview {
    let (label, workspace) = (&plan.own.label, &plan.vault.workspace);
    let repo = plan.repo_name.as_ref().map_or_else(|| plan.repo_key.clone(), |name| format!("{name} ({})", plan.repo_key));
    let file_list = plan.files.iter().map(|path| name_of(path)).collect::<Vec<_>>().join(", ");
    let mut rows = vec![row("Repo", repo), row("Workspace", workspace), row("From clone", label), row("Files", &file_list)];
    if !plan.skipped.is_empty() {
        rows.push(row("Not pushed", files_text(plan.skipped.iter().map(|(path, state)| (path, *state)))));
    }
    let mut sections = vec![fields("Push secret files", rows)];
    sections.extend(plan.files.iter().zip(compares).map(|(path, compared)| compare_section(path, compared)));
    if plan.updates.is_empty() {
        sections.push(titled_text("Clones that will be updated", format!("No other clone of this repo in {workspace} receives these files.")));
    } else {
        let update = |update: &CloneFiles| {
            row(clone_label(&plan.vault, &update.clone), files_text(update.files.iter().map(|(path, state)| (path, describe_state(*state)))))
        };
        sections.push(fields("Clones that will be updated", plan.updates.iter().map(update).collect()));
    }
    if !plan.flagged.is_empty() {
        let line = |kept: &CloneFiles| {
            format!("{}: {}", clone_label(&plan.vault, &kept.clone), files_text(kept.files.iter().map(|(path, state)| (path, state.as_str()))))
        };
        sections.push(titled_text("Clones left flagged", plan.flagged.iter().map(line).collect::<Vec<_>>().join("\n")));
    }
    sections.push(caution(format!(
        "Approving makes {label}'s copy of {file_list} the vault's version and overwrites that file in every clone listed above. Older versions stay only in the vault's history."
    )));
    let n = plan.files.len();
    let vault = plan.repo_name.as_ref().unwrap_or(&plan.repo_key);
    ApprovalPreview {
        title: format!("{} wants to push {n} secret file{} from {label} to the {vault} vault", agent_label(caller), if n == 1 { "" } else { "s" }),
        scope_label: format!("Repo {} in workspace {workspace}", plan.repo_key),
        sections,
        pins: Some(plan_pins(plan, compares)),
        ..Default::default()
    }
}

#[derive(Deserialize)]
struct PushArgs {
    files: Option<Vec<String>>,
}

fn push_secret_files() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "push_secret_files".to_owned(),
        title: "Push secret files".to_owned(),
        description: "Push this project's modified secret files (.env and others managed by the repo's Secret files vault) to the vault and every other clone of the repo in this workspace. Only this chat's own project. The user approves a card listing the changed variable names and the clones overwritten.".to_owned(),
        input: z::shape([
            (
                "files",
                z::array(z::string().min(1).max(SECRET_FILE_PATH_MAX))
                    .min(1)
                    .max(SECRET_FILES_MAX_PER_VAULT)
                    .optional()
                    .describe("Managed paths to push; default every modified one."),
            ),
            ("reason", z::string().max(300).optional().describe("Why, in a sentence: shown on the approval card.")),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::SecretFiles,
        tier: Tier::Admin.into(),
        annotations: DESTRUCTIVE,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: PushArgs, ctx: ScopeContext| {
        let plan = push_plan(args.files.as_deref(), &ctx).await?;
        // The push writes the chat's own project's vault copy and the other clones' files.
        let own = ctx.caller.thread().map(|caller| caller.project_path.clone());
        let projects = own.into_iter().chain(plan.updates.into_iter().map(|update| update.clone.project_path));
        Ok(ScopeClaim { projects: projects.filter(|path| !path.is_empty()).collect(), reads: ScopeReads::Content, writes: true, ..Default::default() })
    };
    let approval = async |args: PushArgs, ctx: ScopeContext| {
        let plan = push_plan(args.files.as_deref(), &ctx).await?;
        let compares = plan_compares(&*ctx.api, &plan).await?;
        Ok(push_preview(&plan, &compares, &ctx.caller))
    };
    define_tool(OrquesterTool::new(spec, scope, run_push).with_admin_family(AdminFamily::SecretFiles).with_approval(approval))
}

async fn run_push(args: PushArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let plan = push_plan(args.files.as_deref(), &ctx).await?;
    let compares = plan_compares(api, &plan).await?;
    let pins = ctx.approval.as_ref().and_then(|approval| approval.pins.as_ref());
    if pins.is_some_and(|pins| *pins != plan_pins(&plan, &compares)) {
        let message = "The secret files changed after the card opened (a file, its variables or the vault's version); nothing was pushed. Call push_secret_files again.";
        return Err(tool_error("PREVIEW_STALE", message));
    }
    // The tokens the card pinned (equal to these, or the card was stale above): the daemon pushes only those bytes.
    let expect = plan_tokens(&plan, &compares);
    let body = SecretFilesCloneRequest {
        workspace: plan.vault.workspace.clone(),
        repo_key: plan.repo_key.clone(),
        project_path: plan.clone.project_path.clone(),
        files: Some(plan.files.clone()),
        expect: (!expect.is_empty()).then(|| expect.into_iter().map(|(path, token)| (path, Some(token))).collect()),
    };
    let opts = DaemonRequestOptions { body: Some(json::to_value(&body)), ..Default::default() };
    let res = api.request(DaemonMethod::Post, secret_files_routes::PUSH, opts).await?;
    if res.status == 409 && json::get_str(&res.body, &["code"]) == Some("CONTENT_CHANGED") {
        let message = "A secret file changed after the card was approved; nothing was pushed. Call push_secret_files again.";
        return Err(tool_error("CONTENT_CHANGED", message));
    }
    let mut after: Value = expect_ok(res)?;
    // The push is done: an answer this build cannot read only leaves the clones out.
    let clones = after.get_mut("vault").and_then(|vault| vault.get_mut("clones")).map(Value::take);
    let clones: Option<Vec<SecretFilesClone>> = clones.and_then(|clones| json::from_value(clones).ok());
    let (mut updated_clones, mut still_flagged) = (vec![], vec![]);
    for clone in clones.iter().flatten().filter(|clone| clone.project_name != plan.clone.project_name) {
        // The vault's version moved: a clone synced with it now received the pushed copy.
        let states = plan.files.iter().filter_map(|path| Some((path, state_of(clone, path)?)));
        let (updated, flagged): (Vec<_>, Vec<_>) = states.partition(|(_, state)| *state == SecretFileState::Synced);
        let mut add = |list: &mut Vec<Map<String, Value>>, files: Value| {
            let mut row = Map::new();
            set(&mut row, "project", clone_label(&plan.vault, clone));
            set(&mut row, "files", files);
            list.push(row);
        };
        if !updated.is_empty() {
            add(&mut updated_clones, updated.iter().map(|(path, _)| name_of(path)).collect());
        }
        if !flagged.is_empty() {
            add(&mut still_flagged, flagged.iter().map(|(path, state)| Value::Object(file_row(path, state))).collect());
        }
    }
    let mut result = Map::new();
    set(&mut result, "pushed", plan.files.iter().map(|path| name_of(path)).collect::<Vec<_>>());
    set(&mut result, "project", &plan.own.label);
    set(&mut result, "repoKey", &plan.repo_key);
    set(&mut result, "updatedClones", updated_clones);
    if !still_flagged.is_empty() {
        set(&mut result, "stillFlagged", still_flagged);
    }
    if !plan.skipped.is_empty() {
        set(&mut result, "notPushed", plan.skipped.iter().map(|(path, state)| file_row(path, state)).collect::<Vec<_>>());
    }
    if let Some(source) = clones.iter().flatten().find(|clone| clone.project_name == plan.clone.project_name) {
        let states = source.files.iter().filter(|file| plan.files.contains(&file.path)).map(|file| file_row(&file.path, file.state));
        set(&mut result, "sourceStates", states.collect::<Vec<_>>());
    }
    Ok(result)
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([secret_files_status(), push_secret_files()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn secret_files_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "secret_files_test.rs"]
mod secret_files_test;
