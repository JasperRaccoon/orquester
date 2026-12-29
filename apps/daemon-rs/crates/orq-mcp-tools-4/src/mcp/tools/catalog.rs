//! Port of apps/daemon/src/mcp/tools/catalog.ts
//!
//! Catalog family module `catalog` (Discovery:
//! list_projects, list_agents, list_conversations).
use super::{object, object_of, set, tolerate_rows, tool_error, with_query};
use futures::future::join_all;
use orq_api_5::api_pkg::{
    AccountSummary, AgentConversationHome, AgentConversationSummary, AgentConversationsResponse, ProjectSummary, RecentProjectSummary, ToolsetId, WorkspaceGitAccount,
    WorkspaceSummary,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RUNTIME_MODE_HINTS, RUNTIME_MODE_LABELS, RUNTIME_MODES, RuntimeMode, ThreadHeadQuery};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{ToolError, expect_ok};
use orq_mcp_1::mcp::result::{MAX_RESULT_BYTES, result_bytes};
use orq_mcp_2::mcp::addressing::named_or_own_project;
use orq_mcp_3::mcp::agents::{
    AgentModelView, AgentView, ListedAgentView, LoadAgentsOptions, find_agent, find_model, fit_agent_views, load_agents, name_list,
};
use orq_mcp_4::mcp::profiles::{ProfileRow, load_profiles, profile_listing};
use orq_mcp_4::mcp::reads::{list_sessions, read_thread_head};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, OrquesterTool, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, ThreadCaller, Tier, ToolCaller, ToolSpec,
    define_tool,
};
use orq_mcp_gate_1::mcp::gate::turn_policy::runtime_modes_up_to;
use rt::json::{self, Map, Value};
use rt::path::basename;
use rt::promise::{finish2, finish4};
use rt::uri::encode_uri_component;
use rt::{Result, console, intl, sort};
use serde::Deserialize;
use serde_json::json;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use zod::z;

/// One workspace's projects, or (`Err`) the warning that stands in for them: a workspace that cannot be read is left out rather than
/// failing the whole list (fail-soft, as `/api/agents/conversations` is by design).
async fn read_workspace(api: &dyn DaemonApi, workspace: &str) -> std::result::Result<Vec<ProjectSummary>, String> {
    let path = format!("/api/workspaces/{}/projects", encode_uri_component(workspace));
    let read = api.request(DaemonMethod::Get, &path, DaemonRequestOptions::default()).await.and_then(|mut res| {
        tolerate_rows::<ProjectSummary>(Some(&mut res.body));
        expect_ok(res)
    });
    read.map_err(|error| {
        let cause = match error.downcast_ref::<ToolError>() {
            Some(error) => format!("{}: {}", error.code, error.message),
            None => {
                // A thrown call's text can name a host path: it is logged here and never returned, as send_command does.
                console::error(&format!("[mcp] daemon call failed {error:?}"));
                "HOST_UNAVAILABLE: The daemon call failed.".to_owned()
            }
        };
        format!("Workspace \"{workspace}\" was left out: its projects could not be read ({cause}).")
    })
}

/// The workspace's git identity as a list may show it: label, login, provider, never a key, key path or token. `git_account_id` is
/// joined with `/api/accounts`; `None`: no binding, or an account that no longer exists.
pub fn workspace_git_account(ws: &WorkspaceSummary, accounts: &[AccountSummary]) -> Option<WorkspaceGitAccount> {
    let id = json::non_empty(ws.git_account_id.as_ref().and_then(Option::as_deref))?;
    let account = accounts.iter().find(|account| account.id == id)?;
    Some(WorkspaceGitAccount { label: account.label.clone(), login: account.login.clone(), provider: account.provider })
}

/// Which workspaces a caller sees whole: an external or Full-access caller every one; a chat below
/// Full access only its own workspace (another one only when it names it, `workspace`, carded by its scope) and the rest as
/// `excludedWorkspaces` counts. A chat with no project has no own workspace.
fn sees_workspace(caller: &ToolCaller, workspace: &str) -> bool {
    caller.thread().is_none_or(|caller| {
        caller.runtime_mode == RuntimeMode::FullAccess || (!caller.project_path.is_empty() && workspace == caller.workspace)
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProjectsArgs {
    workspace: Option<String>,
    query: Option<String>,
    include_archived: bool,
}

/// A discovery list is global metadata, except that a chat below Full access naming ANOTHER workspace reads that workspace's
/// projects: their paths are the targets, so the gate raises the cross-workspace metadata card.
async fn projects_scope(args: ProjectsArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    let none = ScopeClaim { reads: ScopeReads::Metadata, ..Default::default() };
    let Some(workspace) = args.workspace.as_ref().filter(|workspace| !sees_workspace(&ctx.caller, workspace)) else { return Ok(none) };
    // An unknown or unreadable workspace reveals nothing here; `run` refuses or warns as for anyone.
    let Ok(projects) = read_workspace(&*ctx.api, workspace).await else { return Ok(none) };
    let listed = projects.into_iter().filter(|project| args.include_archived || project.is_archived != Some(true));
    Ok(ScopeClaim { projects: listed.map(|project| project.path).collect(), ..none })
}

/// A listed project, with what the list is ordered by.
struct ProjectRow {
    workspace: String,
    /// `<workspace>/<name>`.
    label: String,
    last_interacted_at: Option<String>,
    row: Map<String, Value>,
}

/// Recent first, those never opened last; then by name.
fn compare_rows(a: &ProjectRow, b: &ProjectRow) -> Ordering {
    if a.last_interacted_at == b.last_interacted_at {
        return intl::locale_compare(&a.label, &b.label);
    }
    match (json::non_empty(a.last_interacted_at.as_deref()), json::non_empty(b.last_interacted_at.as_deref())) {
        (None, _) => Ordering::Greater,
        (_, None) => Ordering::Less,
        (Some(a), Some(b)) => b.cmp(a),
    }
}

/// list_projects' result (`result(rows, omitted)`) with the rows, in list order, that fit it: the last ones are left out, `truncated`
/// and `omitted` saying so. A row is counted with its comma, a workspace's first row with that workspace's own entry too.
fn fit_projects(rows: &[ProjectRow], result: impl Fn(&[ProjectRow], usize) -> Map<String, Value>) -> Map<String, Value> {
    let whole = result(rows, 0);
    if result_bytes(&whole) <= MAX_RESULT_BYTES {
        return whole;
    }
    let workspaces = whole["workspaces"].as_array().into_iter().flatten();
    let mut workspace_bytes: HashMap<&str, i64> =
        workspaces.filter_map(|entry| Some((json::get_str(entry, &["name"])?, result_bytes(entry) + 1))).collect();
    let mut used = result_bytes(&result(&[], rows.len()));
    let mut kept = 0;
    for project in rows {
        used += result_bytes(&project.row) + 1 + workspace_bytes.remove(project.workspace.as_str()).unwrap_or(0);
        if used > MAX_RESULT_BYTES {
            break;
        }
        kept += 1;
    }
    result(&rows[..kept], rows.len() - kept)
}

async fn run_projects(args: ProjectsArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let (api, caller) = (&*ctx.api, &ctx.caller);
    let get = |path: &'static str| api.request(DaemonMethod::Get, path, DaemonRequestOptions::default());
    let (mut workspaces, mut recent, sessions, mut accounts) =
        finish4(get("/api/workspaces"), get("/api/projects/recent"), list_sessions(api, None), get("/api/accounts")).await?;
    tolerate_rows::<WorkspaceSummary>(Some(&mut workspaces.body));
    tolerate_rows::<RecentProjectSummary>(Some(&mut recent.body));
    tolerate_rows::<AccountSummary>(Some(&mut accounts.body));
    let workspaces: Vec<WorkspaceSummary> = expect_ok(workspaces)?;
    // Recency only orders the list: without it the list is alphabetical, not a failure.
    let recent: Vec<RecentProjectSummary> = if recent.status < 400 { json::from_value(recent.body)? } else { vec![] };
    // Git identities only label the list: without the accounts store each reads as null.
    let accounts: Vec<AccountSummary> = if accounts.status < 400 && accounts.body.is_array() { json::from_value(accounts.body)? } else { vec![] };
    let named = args.workspace.as_deref();
    let mut warnings: Vec<String> = Vec::new();
    if let Some(name) = named {
        let Some(workspace) = workspaces.iter().find(|ws| ws.name == name) else {
            let names: Vec<&str> = workspaces.iter().map(|ws| ws.name.as_str()).collect();
            return Err(tool_error("INVALID_ARGUMENT", format!("Unknown workspace \"{name}\". Workspaces: {}.", name_list(&names))));
        };
        if workspace.is_archived == Some(true) && !args.include_archived {
            warnings.push(format!("Workspace \"{name}\" is archived; pass includeArchived: true to list its projects."));
        }
    }
    let shown_archive = |ws: &WorkspaceSummary| ws.is_archived != Some(true) || args.include_archived;
    let listed: Vec<&WorkspaceSummary> = workspaces
        .iter()
        .filter(|ws| named.map_or_else(|| sees_workspace(caller, &ws.name), |named| ws.name == named) && shown_archive(ws))
        .collect();
    let excluded: Vec<Value> = workspaces
        .iter()
        .filter(|ws| named.is_none() && shown_archive(ws) && !sees_workspace(caller, &ws.name))
        .map(|ws| {
            let archived = if args.include_archived { 0 } else { ws.archived_project_count.unwrap_or(0) };
            json!({ "workspace": ws.name, "projectCount": (ws.project_count - archived).max(0) })
        })
        .collect();
    let reads = join_all(listed.iter().map(|ws| read_workspace(api, &ws.name))).await;
    let needle = args.query.as_deref().map(str::to_lowercase);
    // The caller's own project, by name (its path is canonical, a listing's may be spelt through a link).
    let own = caller.thread().filter(|caller| !caller.project_path.is_empty());
    let own = own.map(|caller| (caller.workspace.as_str(), basename(&caller.project_path)));
    // Its repository, whatever the filters list: read from its own workspace when that is not listed.
    let mut own_repo_id: Option<String> = None;
    if let Some((workspace, name)) = &own {
        let repo_of = |projects: &[ProjectSummary]| projects.iter().find(|project| project.name == *name).and_then(|project| project.repo_id.clone());
        own_repo_id = match listed.iter().zip(&reads).find(|(ws, _)| ws.name == *workspace) {
            Some((_, read)) => read.as_ref().ok().and_then(|projects| repo_of(projects)),
            None => read_workspace(api, workspace).await.ok().and_then(|projects| repo_of(&projects)),
        };
    }
    let mut projects: Vec<ProjectRow> = Vec::new();
    for (ws, read) in listed.iter().zip(reads) {
        let read = match read {
            Ok(read) => read,
            Err(warning) => {
                warnings.push(warning);
                continue;
            }
        };
        for project in read {
            let is_own = own.as_ref().is_some_and(|(workspace, name)| ws.name == *workspace && project.name == *name);
            if project.is_archived == Some(true) && !args.include_archived {
                continue;
            }
            let label = format!("{}/{}", ws.name, project.name);
            if needle.as_ref().is_some_and(|needle| !label.to_lowercase().contains(needle)) {
                continue;
            }
            // The daemon's project flag is per-project only; a project of an archived workspace is archived too.
            let is_archived = ws.is_archived == Some(true) || project.is_archived == Some(true);
            let mut row = object(json!({ "workspace": ws.name, "name": project.name, "path": project.path, "isArchived": is_archived }));
            let last_interacted_at = recent.iter().find(|entry| entry.path == project.path).map(|entry| entry.last_interacted_at.clone());
            if let Some(at) = &last_interacted_at {
                set(&mut row, "lastInteractedAt", at);
            }
            set(&mut row, "openSessions", sessions.iter().filter(|session| session.project_path == project.path).count());
            if let Some(repo_id) = json::non_empty(project.repo_id.as_deref()) {
                set(&mut row, "repoId", repo_id);
            }
            if is_own {
                set(&mut row, "current", true);
            } else if own_repo_id.is_some() && project.repo_id == own_repo_id {
                set(&mut row, "sameRepo", true);
            }
            projects.push(ProjectRow { workspace: ws.name.clone(), label, last_interacted_at, row });
        }
    }
    sort::sort_by(&mut projects, compare_rows);
    Ok(fit_projects(&projects, |rows, omitted| {
        let shown: HashSet<&str> = rows.iter().map(|project| project.workspace.as_str()).collect();
        let workspace_row = |ws: &WorkspaceSummary| {
            let mut row = object(json!({ "name": ws.name }));
            if ws.is_archived == Some(true) {
                set(&mut row, "isArchived", true);
            }
            set(&mut row, "gitAccount", workspace_git_account(ws, &accounts));
            row
        };
        let workspace_rows: Vec<_> = listed.iter().filter(|ws| shown.contains(ws.name.as_str())).map(|ws| workspace_row(ws)).collect();
        let rows: Vec<_> = rows.iter().map(|project| &project.row).collect();
        let mut result = object(json!({ "projects": rows, "workspaces": workspace_rows }));
        if omitted > 0 {
            set(&mut result, "truncated", true);
            set(&mut result, "omitted", omitted);
        }
        if !excluded.is_empty() {
            set(&mut result, "excludedWorkspaces", &excluded);
        }
        if !warnings.is_empty() {
            set(&mut result, "warnings", &warnings);
        }
        result
    }))
}

fn list_projects() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "list_projects".into(),
        title: "List projects".into(),
        description: "Projects (workspace/name, path), recent first, with open-session counts. Clones of one repo share `repoId`; `workspaces` gives each workspace's git account. workspace/name is other tools' `project`.".into(),
        input: z::shape([
            ("workspace", z::string().min(1).optional().describe("Only this workspace.")),
            ("query", z::string().trim().min(1).max(200).optional().describe("Filter on workspace/name.")),
            ("includeArchived", z::boolean().default(false)),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
    };
    let note = "`current`: this chat's project; `sameRepo`: its clones. Below Full access other workspaces are only counted.";
    define_tool(OrquesterTool::new(spec, projects_scope, run_projects).with_chat_note(note))
}

/// The permission modes with the composer's labels and hints (`api_pkg/agent_chat/model_selection.rs`).
fn permission_modes() -> Vec<Value> {
    RUNTIME_MODES.iter().map(|&id| json!({ "id": id, "label": RUNTIME_MODE_LABELS[id], "hint": RUNTIME_MODE_HINTS[id] })).collect()
}

/// Whether a model matches a `query`: slug, name, chip label or sub-provider contain it (any case).
fn model_matches(model: &AgentModelView, needle: &str) -> bool {
    let texts = [Some(&model.slug), Some(&model.name), model.short_name.as_ref(), model.sub_provider.as_ref()];
    texts.into_iter().flatten().any(|text| text.to_lowercase().contains(needle))
}

/// An agent as a chat caller sees it: accounts and the provider login without email; modes are `allowedRuntimeModes`.
fn chat_agent_view(agent: &AgentView) -> Map<String, Value> {
    let without_email = |value: &Value| {
        let mut object = value.as_object().cloned().unwrap_or_default();
        json::delete(&mut object, "email");
        Value::Object(object)
    };
    let mut view = object_of(agent);
    for key in ["runtimeModes", "defaultRuntimeMode"] {
        json::delete(&mut view, key);
    }
    if let Some(auth) = json::delete(&mut view, "auth") {
        set(&mut view, "auth", without_email(&auth));
    }
    if let Some(Value::Array(accounts)) = json::delete(&mut view, "accounts") {
        set(&mut view, "accounts", accounts.iter().map(without_email).collect::<Vec<_>>());
    }
    view
}

/// This chat's own agent, model, options, permission mode and account: what a chat it opens with the same agent inherits.
async fn this_thread(api: &dyn DaemonApi, caller: &ThreadCaller) -> Result<Map<String, Value>> {
    let query = ThreadHeadQuery::default();
    let (sessions, own) = finish2(list_sessions(api, None), read_thread_head(api, &caller.thread_id, &query)).await?;
    let Some(tab) = sessions.into_iter().find(|session| session.id == caller.thread_id) else {
        return Err(tool_error("THREAD_NOT_FOUND", "This chat is no longer open."));
    };
    let selection = own.head.model_selection;
    let options: Map<String, Value> =
        selection.options.into_iter().flatten().map(|option| (option.id, json::to_value(&option.value))).collect();
    Ok(object(json!({
        "agent": tab.ref_id,
        "model": selection.model,
        "options": options,
        "runtimeMode": caller.runtime_mode,
        // The tab record spells the system identity as an absent id.
        "accountId": json::non_empty(tab.account_id.as_deref()).unwrap_or("system"),
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentsArgs {
    agent: Option<String>,
    model: Option<String>,
    query: Option<String>,
    include_legacy: bool,
    include_legacy_models: Option<bool>,
}

async fn run_agents(args: AgentsArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    if args.model.is_some() && args.agent.is_none() {
        let message = "model needs agent: a model is looked up in one agent's catalogue — list_agents {agent, model}.";
        return Err(tool_error("INVALID_ARGUMENT", message));
    }
    let api = &*ctx.api;
    let include_legacy_models = args.include_legacy || args.include_legacy_models == Some(true);
    let args = AgentCatalogArgs { agent: args.agent, model: args.model, query: args.query, include_legacy_models };
    let profiles = ProfilesFrame::read(api).await;
    let mut frame = Map::new();
    if let Some(caller) = ctx.caller.thread() {
        set(&mut frame, "thisThread", this_thread(api, caller).await?);
        set(&mut frame, "allowedRuntimeModes", runtime_modes_up_to(caller.runtime_mode));
    }
    set(&mut frame, "permissionModes", permission_modes());
    frame.extend(profiles.frame(None));
    let view: Option<AgentViewFn> = if ctx.caller.is_external() { None } else { Some(&chat_agent_view) };
    let agents = agent_catalog(api, &args, MAX_RESULT_BYTES - result_bytes(&frame) - 12, view).await?;
    let adapter = agents.first().filter(|_| args.agent.is_some()).and_then(|agent| agent.get("adapter")).and_then(Value::as_str);
    let narrowed = adapter.map(|adapter| profiles.frame(Some(adapter))).unwrap_or_default();
    let mut result = object(json!({ "agents": agents }));
    result.extend(frame);
    result.extend(narrowed);
    Ok(result)
}

fn list_agents_tool() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "list_agents".into(),
        title: "List launchable agents".into(),
        description: "Per chat agent: enabled, installed, status, models (isDefault: used when a launch names none; options with values and default), permission modes, capabilities, accounts. Only enabled agents open. Legacy models (isLegacy) only with includeLegacy. Cut catalogue (optionsOmitted, modelsTruncated): ask {agent, model}. `profiles`: the Agent Profiles create_session and fork_session take (`profile`), each agent's readiness.".into(),
        input: z::shape([
            ("agent", z::string().min(1).max(64).optional().describe("Only this agent.")),
            ("model", z::string().min(1).max(200).optional().describe("With agent: this model only, options whole.")),
            ("query", z::string().trim().min(1).max(200).optional().describe("Filter models by slug, name, shortName, subProvider.")),
            ("includeLegacy", z::boolean().default(false)),
            ("includeLegacyModels", z::boolean().optional().describe("Old includeLegacy.")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
    };
    let scope = async |_args: AgentsArgs, _ctx: ScopeContext| Ok(ScopeClaim { reads: ScopeReads::Metadata, ..Default::default() });
    let note = "`thisThread`: this chat's settings, inherited by same-agent chats you open; `allowedRuntimeModes`: modes those may take.";
    define_tool(OrquesterTool::new(spec, scope, run_agents).with_chat_note(note).with_external_only_input(&["includeLegacyModels"]))
}

/// The most Agent Profiles list_agents lists; `profilesOmitted` counts the rest.
const MAX_LISTED_PROFILES: usize = 50;

/// list_agents' `profiles`: every Agent Profile with each agent's readiness, sized before the agents (the
/// catalogue fits what is left), and narrowed to the one agent `{agent}` asks about (never larger, so the budget holds). `None` when
/// the daemon cannot list them.
struct ProfilesFrame(Option<Vec<ProfileRow>>);

impl ProfilesFrame {
    async fn read(api: &dyn DaemonApi) -> Self {
        Self(load_profiles(api).await.unwrap_or(None))
    }

    /// The `profiles` keys, each profile's readiness for `adapter` alone when one is given.
    fn frame(&self, adapter: Option<&str>) -> Map<String, Value> {
        let Some(rows) = &self.0 else { return Map::new() };
        let listed = &rows[..rows.len().min(MAX_LISTED_PROFILES)];
        let mut frame = object(json!({ "profiles": profile_listing(listed, adapter.as_ref().map(std::slice::from_ref)) }));
        if rows.len() > listed.len() {
            set(&mut frame, "profilesOmitted", rows.len() - listed.len());
        }
        frame
    }
}

/// [`agent_catalog`]'s arguments: what the listing is narrowed to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentCatalogArgs {
    pub agent: Option<String>,
    pub model: Option<String>,
    pub query: Option<String>,
    pub include_legacy_models: bool,
}

/// How a caller sees one agent: the object listed for it (its `models` shaped as [`AgentView`]'s, so that the listing still fits).
pub type AgentViewFn<'a> = &'a dyn Fn(&AgentView) -> Map<String, Value>;

/// list_agents' listing (also the legacy session tools' `agent_catalog`): every agent, one agent, or one agent's model with its full
/// options, the models narrowed by `query`, within `budget` bytes of `{agents}` JSON (`fit_agent_views`), each agent shaped by `view`
/// (the chat caller's; `None`: as it is). A `model` without an `agent` is the caller's to refuse first.
pub async fn agent_catalog(
    api: &dyn DaemonApi,
    args: &AgentCatalogArgs,
    budget: i64,
    view: Option<AgentViewFn<'_>>,
) -> Result<Vec<ListedAgentView>> {
    // A model named outright is found even when legacy: the flag only trims a listing.
    let include_legacy_models = args.include_legacy_models || (args.agent.is_some() && args.model.is_some());
    let mut agents = load_agents(api, LoadAgentsOptions { include_legacy_models }).await?;
    let shape = |agent: &AgentView| view.map_or_else(|| object_of(agent), |view| view(agent));
    if let Some(id) = &args.agent {
        let agent = find_agent(&agents, id)?.clone();
        if let Some(model) = &args.model {
            let models = vec![find_model(&agent, model)?.clone()];
            return Ok(vec![shape(&AgentView { models, ..agent })]);
        }
        agents = vec![agent];
    }
    if let Some(query) = &args.query {
        let needle = query.to_lowercase();
        for agent in &mut agents {
            agent.models.retain(|model| model_matches(model, &needle));
        }
        // An agent none of whose models matches is left out, unless it was named.
        agents.retain(|agent| args.agent.is_some() || !agent.models.is_empty());
    }
    Ok(fit_agent_views(&agents.iter().map(shape).collect::<Vec<_>>(), budget))
}

/// Conversation rows (newest first) that fit one result: the oldest are left out (`ok()` would otherwise cut the JSON and lose them
/// all), `truncated` and `omitted` saying so. Linear: each row is measured once, with the comma before it (every row but the first);
/// only the small frame is re-measured, as `omitted`'s digits move.
fn fit_conversations(rows: &[Map<String, Value>]) -> Map<String, Value> {
    let sizes: Vec<i64> = rows.iter().enumerate().map(|(i, row)| result_bytes(row) + i64::from(i > 0)).collect();
    if result_bytes(&json!({ "conversations": [] })) + sizes.iter().sum::<i64>() <= MAX_RESULT_BYTES {
        return object(json!({ "conversations": rows }));
    }
    let cut = |kept: &[Map<String, Value>], omitted: usize| object(json!({ "conversations": kept, "truncated": true, "omitted": omitted }));
    let mut used = 0;
    let mut kept = 0;
    // The rows kept are the newest ones, a prefix: the first row that does not fit ends it.
    for size in sizes {
        if result_bytes(&cut(&[], rows.len() - kept - 1)) + used + size > MAX_RESULT_BYTES {
            break;
        }
        used += size;
        kept += 1;
    }
    cut(&rows[..kept], rows.len() - kept)
}

#[derive(Deserialize)]
struct ConversationsArgs {
    project: Option<String>,
    agent: Option<String>,
    #[serde(with = "rt::serde_ext::int")]
    limit: i64,
}

async fn run_conversations(args: ConversationsArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let project = named_or_own_project(args.project.as_deref(), &ctx).await?;
    let (registry, mut conversations) = finish2(
        ctx.api.request(DaemonMethod::Get, "/api/registry", DaemonRequestOptions::default()),
        ctx.api.request(DaemonMethod::Get, "/api/agents/conversations", with_query([("path", &project.path)])),
    )
    .await?;
    // As list_agents: without the registry no row's resumability is known, and `false` on every row would be a lie.
    if registry.status >= 400 {
        return Err(tool_error("INTERNAL", "Could not read the agent registry."));
    }
    let entries = json::get_array(&registry.body, &["agents"]).map_or(&[][..], Vec::as_slice);
    let agents: Vec<&str> = entries.iter().filter_map(|entry| json::get_str(entry, &["id"])).collect();
    // The GUI's `isResumableByInstalledAgent`: a chat agent, and an enabled one, as create_session refuses any other.
    let launchable = |entry: &&Value| {
        json::non_empty(json::get_str(entry, &["chat", "adapter"])).is_some() && json::get(entry, &["enabled"]) == Some(&Value::Bool(true))
    };
    let launchable: HashSet<&str> = entries.iter().filter(launchable).filter_map(|entry| json::get_str(entry, &["id"])).collect();
    tolerate_rows::<AgentConversationSummary>(conversations.body.get_mut("conversations"));
    let res: AgentConversationsResponse = expect_ok(conversations)?;
    let row = |conversation: &AgentConversationSummary| {
        let agent = &conversation.agent_ref_id;
        let mut row = object(json!({ "id": conversation.id, "agent": agent, "title": conversation.title }));
        if let Some(preview) = json::non_empty(conversation.preview.as_deref()) {
            set(&mut row, "preview", preview);
        }
        set(&mut row, "updatedAt", &conversation.updated_at);
        set(&mut row, "home", conversation.home.unwrap_or(AgentConversationHome::System));
        if let Some(account_id) = json::non_empty(conversation.account_id.as_deref()) {
            set(&mut row, "accountId", account_id);
        }
        set(&mut row, "resumable", launchable.contains(agent.as_str()));
        row
    };
    // Unknown = neither a registry agent nor one a row of this project names; a known agent without rows is an honest [].
    if let Some(agent) = args.agent.as_deref()
        && !agents.contains(&agent)
        && !res.conversations.iter().any(|conversation| conversation.agent_ref_id == agent)
    {
        return Err(tool_error("INVALID_ARGUMENT", format!("Unknown agent \"{agent}\". Valid agents: {}.", name_list(&agents))));
    }
    let wanted = res.conversations.iter().filter(|conversation| args.agent.as_ref().is_none_or(|agent| conversation.agent_ref_id == *agent));
    Ok(fit_conversations(&wanted.take(args.limit as usize).map(row).collect::<Vec<_>>()))
}

fn list_conversations() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "list_conversations".into(),
        title: "List past conversations".into(),
        description: "A project's provider conversations, newest first. Resume a `resumable` row: create_session {agent: its `agent`, resume: {conversationId: its `id`}}. Over the size cap the oldest rows are left out (truncated, omitted).".into(),
        input: z::shape([
            ("project", z::string().min(1).optional().describe("Path or \"workspace/project\".")),
            ("agent", z::string().min(1).optional().describe("Only this agent's rows.")),
            ("limit", z::number().int().min(1).max(200).default(20)),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::ChatExtras,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
    };
    let scope = async |args: ConversationsArgs, ctx: ScopeContext| {
        let project = named_or_own_project(args.project.as_deref(), &ctx).await?;
        Ok(ScopeClaim { projects: vec![project.path], reads: ScopeReads::Metadata, ..Default::default() })
    };
    define_tool(OrquesterTool::new(spec, scope, run_conversations))
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([list_projects(), list_agents_tool(), list_conversations()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn catalog_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
