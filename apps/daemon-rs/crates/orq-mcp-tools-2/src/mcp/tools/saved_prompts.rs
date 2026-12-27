//! Port of apps/daemon/src/mcp/tools/saved-prompts.ts
//!
//! Catalog family module `saved-prompts` (`list_saved_prompts`, `update_saved_prompts`): unified MCP design 2026-10-15 §4 rows 24–25,
//! §4.1 "Saved prompts" (D-16). Both audiences.
//!
//! Tiers of `update_saved_prompts` (chat callers; external callers are full trust):
//! - create: Act; the daemon stamps `createdBy: agent` from the call's principal;
//! - update / delete of an agent-created prompt no workflow references: Act;
//! - of a prompt no agent created (the user's): Admin, family `saved-prompts`;
//! - of any prompt a workflow's agent block references (the daemon's workflow reference index, `workflows_referencing_prompt`): Admin,
//!   family `workflows`; the card names those workflows and shows the change, because a referenced prompt is live workflow code; never
//!   grantable. When the index cannot tell (a definition this build cannot read), the prompt counts as used: fail closed.
//!
//! The prompt's kind is read in `scope`, which resolves the call's tier and family on the claim (`ScopeClaim::resolved`); `approval`
//! reads it again and pins what it showed; `run` re-reads it before writing: a prompt that became referenced meanwhile is refused
//! (`PERMISSION_DENIED`, call again), and one whose claimed project changed, or that changed after its card, is `PREVIEW_STALE`.
//! Pinning is external-only, and the daemon refuses pinning an agent-created prompt from anyone but the user.
//!
//! Which project a prompt belongs to, for the gate: the project of its stored `project_path`, the checkout that first saved it,
//! validated by the daemon when the prompt was created (a create stamps the project it is made in: by default the chat's own). NEVER
//! its repository key: the key comes from the checkout's Git origin, which an agent can rewrite. The daemon still shares a project
//! prompt with every checkout of its repository (the right rail lists it there), but that sharing never widens what the gate treats as
//! the caller's own: a sibling checkout's prompt is that sibling's (same workspace, or another), classified as §5.2 says (S13). A
//! prompt whose first checkout is no project any more cannot be classified: `unknown_projects`, a boundary card naming it in every
//! mode, never grantable. `list_saved_prompts` shows a shared prompt only as that first checkout's prompts would be shown; one from
//! another workspace reaches a chat below Full access only as a count.
//!
//! Every read before an approval (scope, the card) is read-only: `?readOnly=1` lists upgrade no stored record.
use super::desktop_preview::agent_label;
use super::workflow_preview::workflows_referencing_prompt;
use super::{caution, diff, fields, is_full_access, own_project_ref, plain_code, row, set, text, untitled_fields};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AdminFamily, ApprovalPreviewChange, ApprovalPreviewChangeKind, ApprovalPreviewFieldRow, ApprovalPreviewSection, ApprovalPreviewWarningLevel,
    CreateSavedPromptRequest, SAVED_PROMPT_BODY_MAX, SAVED_PROMPT_DESCRIPTION_MAX, SAVED_PROMPT_TAG_MAX, SAVED_PROMPT_TAGS_MAX, SAVED_PROMPT_TITLE_MAX,
    SAVED_PROMPT_WORKFLOW_USES_CHANGED, SavedPrompt, SavedPromptCreatorKind, SavedPromptWorkflowUse, TOOL_APPROVAL_REASON_MAX_CHARS, ToolsetId,
    UpdateSavedPromptRequest,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_mcp_1::mcp::errors::{ToolError, daemon_error};
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, MAX_RESULT_BYTES, clip_text, fit_json_bytes, result_bytes};
use orq_mcp_2::mcp::addressing::{CanonicalProject, TargetClass, canonical_project, classify_target, project_names_for, resolve_project};
use orq_mcp_4::mcp::reads::list_sessions;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallContext, OrquesterTool, PerCall, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, ScopeResolution,
    ThreadCaller, Tier, ToolAnnotations, ToolCaller, ToolResultKind, ToolSpec, closed_world, define_tool,
};
use rt::json::{self, Map, Value};
use rt::path::join;
use rt::uri::encode_uri_component;
use rt::{Result, intl, sort, str16};
use serde::Deserialize;
use std::collections::HashMap;
use std::rc::Rc;
use zod::z;

const ROUTE: &str = "/api/saved-prompts";
/// The longest-common-subsequence table is used while it stays small; past it, the changed middle is one block.
const LCS_MAX_CELLS: usize = 4_000_000;
/// Lines of context around a hunk.
const CONTEXT: usize = 3;

fn tool_error(code: &str, message: impl Into<String>) -> rt::Error {
    ToolError::new(code, message).into()
}

// Reads

/// Where a call looks: a project's path as the store spells it (`<workspaces_dir>/<ws>/<p>`), or the global prompts (the default).
#[derive(Default)]
struct Place {
    project_path: Option<String>,
    /// `ws/p`, or "" for the global prompts.
    label: String,
}

/// `project` resolved; a chat caller naming none means its own project (none: the global prompts).
async fn place_of(project: Option<&str>, ctx: &ScopeContext) -> Result<Place> {
    let caller = ctx.caller.thread();
    let Some(r#ref) = project.map(str::to_owned).or_else(|| own_project_ref(caller)) else { return Ok(Place::default()) };
    let names = resolve_project(&*ctx.api, &r#ref, caller).await?;
    let (Some(workspace), Some(name)) = (json::non_empty(names.workspace.as_deref()), json::non_empty(names.name.as_deref())) else {
        return Err(tool_error("PROJECT_NOT_FOUND", "Saved prompts belong to a project inside a workspace."));
    };
    Ok(Place { project_path: Some(join(&[&ctx.api.workspaces_dir(), workspace, name])), label: format!("{workspace}/{name}") })
}

/// How [`listing`] reads.
#[derive(Clone, Copy)]
enum Listed {
    /// As the right rail does.
    Whole,
    /// No record upgraded on the way (every read before an approval).
    ReadOnly,
    /// Read-only, and rows without `usedByWorkflows`: the caller reads the reference index itself.
    WithoutUses,
}

/// Every global prompt plus `place`'s (its folder's, and its repository's), the route's list rows; and the place's repository key.
async fn listing(api: &dyn DaemonApi, place: &Place, how: Listed) -> Result<(Vec<SavedPrompt>, Option<String>)> {
    let mut query = IndexMap::new();
    if let Some(path) = &place.project_path {
        query.insert("projectPath".to_owned(), path.clone());
    }
    if !matches!(how, Listed::Whole) {
        query.insert("readOnly".to_owned(), "1".to_owned());
    }
    if matches!(how, Listed::WithoutUses) {
        query.insert("usedByWorkflows".to_owned(), "omit".to_owned());
    }
    let opts = DaemonRequestOptions { query: (!query.is_empty()).then_some(query), ..Default::default() };
    let mut body = accepted(api.request(DaemonMethod::Get, ROUTE, opts).await?)?;
    let repo_key = json::non_empty(json::get_str(&body, &["projectRepoKey"])).map(str::to_owned);
    let prompts = match body.get_mut("prompts").map(Value::take) {
        Some(prompts @ Value::Array(_)) => json::from_value(prompts)?,
        _ => vec![],
    };
    Ok((prompts, repo_key))
}

/// A daemon answer that is not an error.
fn accepted(res: DaemonResponse) -> Result<Value> {
    if res.status >= 400 { Err(daemon_error(&res, None).into()) } else { Ok(res.body) }
}

/// The prompt `id` among the global prompts and `place`'s (read-only; its uses are not read: see [`target_of`]).
async fn find_prompt(api: &dyn DaemonApi, place: &Place, id: &str) -> Result<SavedPrompt> {
    let (prompts, _) = listing(api, place, Listed::WithoutUses).await?;
    prompts.into_iter().find(|prompt| prompt.id == id).ok_or_else(|| {
        let places = if place.project_path.is_some() { format!("the global prompts or {}'s", place.label) } else { "the global prompts".to_owned() };
        let shown = json::quote(&clip_text(id, MAX_ECHO_CHARS));
        let message = format!("No saved prompt with id {shown} among {places}; list_saved_prompts shows the ids — pass the prompt's project.");
        tool_error("SAVED_PROMPT_NOT_FOUND", message)
    })
}

/// The project a stored prompt belongs to for the gate. Never derived from `repo_key`.
enum Origin {
    Global,
    /// Its first checkout's project.
    Project { project: CanonicalProject, label: String },
    /// That path is no project any more.
    Unknown { path: String, label: String },
}

async fn origin_of(api: &dyn DaemonApi, prompt: &SavedPrompt) -> Origin {
    let Some(path) = &prompt.project_path else { return Origin::Global };
    let names = project_names_for(path, &api.workspaces_dir());
    let label = match (json::non_empty(names.workspace.as_deref()), json::non_empty(names.name.as_deref())) {
        (Some(workspace), Some(name)) => format!("{workspace}/{name}"),
        _ => path.clone(),
    };
    match canonical_project(api, path).await {
        Some(project) => Origin::Project { project, label },
        None => Origin::Unknown { path: path.clone(), label },
    }
}

/// The projects a claim reaches for `origin`: the gate's input, also what `run` compares.
fn claimed_of(origin: Origin) -> ScopeClaim {
    match origin {
        Origin::Global => ScopeClaim::default(),
        Origin::Project { project, .. } => ScopeClaim { projects: vec![project.canonical], ..Default::default() },
        Origin::Unknown { path, .. } => ScopeClaim { unknown_projects: Some(vec![path]), ..Default::default() },
    }
}

fn same_claim(a: &ScopeClaim, b: &ScopeClaim) -> bool {
    a.projects == b.projects && a.unknown_projects.as_deref().unwrap_or_default() == b.unknown_projects.as_deref().unwrap_or_default()
}

fn is_agent_created(prompt: &SavedPrompt) -> bool {
    prompt.created_by.as_ref().is_some_and(|by| by.kind == SavedPromptCreatorKind::Agent)
}

fn workflows_of(prompt: &SavedPrompt) -> &[SavedPromptWorkflowUse] {
    prompt.used_by_workflows.as_deref().unwrap_or_default()
}

/// What an agent's edit of `prompt` is (§4.1); `uses_unknown`: workflows may use it (fail closed).
fn edit_kind(prompt: &SavedPrompt, uses_unknown: bool) -> ScopeResolution {
    let admin = |family| ScopeResolution { admin_family: Some(family), ..Tier::Admin.into() };
    if uses_unknown || !workflows_of(prompt).is_empty() {
        return admin(AdminFamily::Workflows);
    }
    if is_agent_created(prompt) { Tier::Act.into() } else { admin(AdminFamily::SavedPrompts) }
}

// list_saved_prompts

/// The caller when what it may see is limited (ruling S13): a chat below Full access.
fn limited(caller: &ToolCaller) -> Option<&ThreadCaller> {
    caller.thread().filter(|caller| !is_full_access(caller))
}

/// The workflows a caller may see by name (§5.2, ruling S13): every one for external callers and Full-access chats; for other chats,
/// those of the chat's own workspace, the rest only counted (a workflow whose workspace is unknown counts as elsewhere: fail closed).
fn set_visible_uses(row: &mut Map<String, Value>, prompt: &SavedPrompt, caller: &ToolCaller) {
    let uses = workflows_of(prompt);
    let shown: Vec<&SavedPromptWorkflowUse> = match limited(caller) {
        None => uses.iter().collect(),
        Some(caller) => uses.iter().filter(|r#use| r#use.workspace.as_ref() == Some(&caller.workspace)).collect(),
    };
    if !shown.is_empty() {
        set(row, "usedByWorkflows", &shown);
    }
    if uses.len() > shown.len() {
        set(row, "usedByWorkflowsElsewhere", uses.len() - shown.len());
    }
}

/// Whether `caller` may see where a prompt was first saved and who made it (ruling S13): always for external callers, Full-access
/// chats, global prompts and the place the call claimed (the gate judged it); else only when that first checkout lies in the caller's
/// own workspace (the stored path's workspace, as the daemon validated it at create).
fn sees_origin(prompt: &SavedPrompt, caller: &ToolCaller, workspaces_dir: &str, place: &Place) -> bool {
    let Some(path) = &prompt.project_path else { return true };
    if Some(path) == place.project_path.as_ref() {
        return true;
    }
    let Some(caller) = limited(caller) else { return true };
    project_names_for(path, workspaces_dir).workspace.is_some_and(|origin| origin == caller.workspace)
}

/// Who may be named as a GLOBAL prompt's creator (`createdBy` beyond its `kind`): for external callers and Full-access chats, anyone;
/// for other chats, the caller itself and chats of its own workspace, the creating thread's workspace read from the open tabs through
/// `DaemonApi`. A thread no tab names (closed, or unknown), or an agent record naming no thread, counts as another workspace's: its
/// details stay out. A non-agent `createdBy` names no chat and is shown as it is.
enum CreatorFilter<'c> {
    Anyone,
    Chats {
        caller: &'c ThreadCaller,
        /// The workspace of each open tab's project, by session id.
        workspace_of: HashMap<String, Option<String>>,
    },
}

impl CreatorFilter<'_> {
    fn names(&self, prompt: &SavedPrompt) -> bool {
        let Self::Chats { caller, workspace_of } = self else { return true };
        // Only an agent record names a chat; one without its thread cannot be placed: hidden.
        let Some(created_by) = prompt.created_by.as_ref().filter(|_| is_agent_created(prompt)) else { return true };
        let Some(thread_id) = &created_by.thread_id else { return false };
        if *thread_id == caller.thread_id {
            return true;
        }
        let workspace = workspace_of.get(thread_id).and_then(|workspace| json::non_empty(workspace.as_deref()));
        workspace.is_some_and(|workspace| workspace == caller.workspace)
    }
}

async fn creator_filter<'c>(api: &dyn DaemonApi, caller: &'c ToolCaller, prompts: &[SavedPrompt]) -> CreatorFilter<'c> {
    let Some(caller) = limited(caller) else { return CreatorFilter::Anyone };
    let names_another = |prompt: &SavedPrompt| {
        let thread_id = prompt.created_by.as_ref().and_then(|by| by.thread_id.as_ref());
        prompt.project_path.is_none() && thread_id.is_some_and(|id| *id != caller.thread_id)
    };
    let mut workspace_of = HashMap::new();
    if prompts.iter().any(names_another) {
        for session in list_sessions(api, None).await.unwrap_or_default() {
            let path = json::non_empty(Some(&session.project_path));
            workspace_of.insert(session.id, path.and_then(|path| project_names_for(path, &api.workspaces_dir()).workspace));
        }
    }
    CreatorFilter::Chats { caller, workspace_of }
}

/// How rows are written: for whom, and where the call looked.
struct Rows<'c> {
    include_body: bool,
    caller: &'c ToolCaller,
    workspaces_dir: String,
    place: &'c Place,
    creators: CreatorFilter<'c>,
}

impl Rows<'_> {
    /// A prompt as a result shows it. `projectPath` (`null`: global; else the checkout that first saved it) is left out, and
    /// `createdBy` reduced to its `kind`, for a prompt first saved in another workspace, for a chat below Full access (S13).
    fn row_of(&self, prompt: &SavedPrompt) -> Map<String, Value> {
        let Value::Object(mut row) = json::to_value(prompt) else { return Map::new() };
        for key in ["body", "usedByWorkflows", "projectPath", "createdBy"] {
            json::delete(&mut row, key);
        }
        let sees = sees_origin(prompt, self.caller, &self.workspaces_dir, self.place);
        if sees {
            set(&mut row, "projectPath", &prompt.project_path);
        }
        if let Some(created_by) = &prompt.created_by {
            if sees && (prompt.project_path.is_some() || self.creators.names(prompt)) {
                set(&mut row, "createdBy", created_by);
            } else {
                set(&mut row, "createdBy", Map::from_iter([("kind".to_owned(), json::to_value(&created_by.kind))]));
            }
        }
        set(&mut row, "scope", if prompt.project_path.is_none() { "global" } else { "project" });
        set_visible_uses(&mut row, prompt, self.caller);
        set(&mut row, "bodyChars", str16::len(&prompt.body));
        if self.include_body {
            set(&mut row, "body", &prompt.body);
        }
        row
    }
}

/// Whether a listed row reaches the caller at all. A prompt the place lists only because its repository key matches belongs to its
/// FIRST checkout: it is shown exactly as that project's own prompts would be: card-free in the caller's project and workspace, from
/// another workspace (or a first checkout that is gone, which could be anywhere) only to Full access; else counted.
async fn reaches_caller(api: &dyn DaemonApi, prompt: &SavedPrompt, caller: &ToolCaller, place: &Place, own: Option<&CanonicalProject>) -> bool {
    if prompt.project_path.is_none() || prompt.project_path == place.project_path || limited(caller).is_none() {
        return true;
    }
    match origin_of(api, prompt).await {
        Origin::Project { project, .. } => classify_target(own, &project) != TargetClass::OtherWorkspace,
        _ => false,
    }
}

fn matches_query(prompt: &SavedPrompt, query: &str) -> bool {
    let needle = str16::trim(query).to_lowercase();
    let mut texts = [&prompt.title, &prompt.description, &prompt.body].into_iter().chain(&prompt.tags);
    needle.is_empty() || texts.any(|text| text.to_lowercase().contains(&needle))
}

/// A listing's result; `omitted`: the rows left out of a truncated one.
fn list_result(prompts: Vec<Map<String, Value>>, truncated: bool, omitted: usize) -> Map<String, Value> {
    let mut result = Map::new();
    set(&mut result, "prompts", prompts);
    if truncated {
        set(&mut result, "truncated", true);
        if omitted > 0 {
            set(&mut result, "omittedPrompts", omitted);
        }
    }
    result
}

/// Rows that fit one result, in order; `omittedPrompts` counts those left out; a lone row too big keeps its body's head.
fn fit_rows(rows: Vec<Map<String, Value>>) -> Map<String, Value> {
    let whole = list_result(rows.clone(), false, 0);
    if result_bytes(&whole) <= MAX_RESULT_BYTES {
        return whole;
    }
    // `omittedPrompts` is written here even at 0: a frame's size never underestimates the result's.
    let frame = |prompts: Vec<Map<String, Value>>, omitted: usize| {
        let mut frame = list_result(prompts, true, 0);
        set(&mut frame, "omittedPrompts", omitted);
        result_bytes(&frame)
    };
    let mut kept = 0;
    let mut used = 0;
    for row in &rows {
        let cost = result_bytes(row) + i64::from(kept > 0);
        if frame(vec![], rows.len() - kept - 1) + used + cost > MAX_RESULT_BYTES {
            break;
        }
        used += cost;
        kept += 1;
    }
    let total = rows.len();
    let mut prompts = rows;
    prompts.truncate(kept.max(1));
    if kept == 0
        && let Some(first) = prompts.first_mut()
    {
        let body = first.get("body").and_then(Value::as_str).unwrap_or_default().to_owned();
        set(first, "body", "");
        set(first, "bodyTruncated", true);
        let room = MAX_RESULT_BYTES - frame(vec![first.clone()], total - 1);
        set(first, "body", fit_json_bytes(&body, room).text);
    }
    let omitted = total - prompts.len();
    list_result(prompts, true, omitted)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListArgs {
    project: Option<String>,
    query: Option<String>,
    include_body: Option<bool>,
}

fn list_saved_prompts() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "list_saved_prompts".to_owned(),
        title: "List saved prompts".to_owned(),
        description: "The user's saved prompts, global plus one project's (shared by every checkout of its Git repo: repoKey; projectPath: where first saved). Rows: id, title, description, tags, scope, pinned, createdBy (absent: the user's), usedByWorkflows (usesUnknown: can't tell), bodyChars; body with includeBody.".to_owned(),
        input: z::shape([
            ("project", z::string().min(1).optional().describe("Path or \"ws/project\".")),
            ("query", z::string().optional().describe("Text to find.")),
            ("includeBody", z::boolean().optional()),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Reads,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: ListArgs, ctx: ScopeContext| {
        let place = place_of(args.project.as_deref(), &ctx).await?;
        Ok(ScopeClaim { projects: place.project_path.into_iter().collect(), reads: ScopeReads::Metadata, ..Default::default() })
    };
    let tool = OrquesterTool::new(spec, scope, run_list_saved_prompts)
        .with_chat_note("Below Full access, prompts shared from another workspace's checkout are only counted (sharedElsewhere).")
        .with_external_note("Default: global only.");
    define_tool(tool)
}

async fn run_list_saved_prompts(args: ListArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let place = place_of(args.project.as_deref(), &ctx).await?;
    let own = match ctx.caller.thread() {
        Some(caller) if !caller.project_path.is_empty() => canonical_project(api, &caller.project_path).await,
        _ => None,
    };
    let (listed, _) = listing(api, &place, Listed::Whole).await?;
    let mut shown: Vec<SavedPrompt> = vec![];
    let mut elsewhere = 0;
    for prompt in listed.into_iter().filter(|prompt| args.query.as_ref().is_none_or(|query| matches_query(prompt, query))) {
        if reaches_caller(api, &prompt, &ctx.caller, &place, own.as_ref()).await {
            shown.push(prompt);
        } else {
            elsewhere += 1;
        }
    }
    // The project's own first, then the global ones; pinned first within each; then by title.
    sort::sort_by(&mut shown, |a, b| {
        let order = a.project_path.is_none().cmp(&b.project_path.is_none()).then_with(|| b.pinned.cmp(&a.pinned));
        order.then_with(|| intl::locale_compare(&a.title, &b.title))
    });
    let creators = creator_filter(api, &ctx.caller, &shown).await;
    let rows = Rows { include_body: args.include_body == Some(true), caller: &ctx.caller, workspaces_dir: api.workspaces_dir(), place: &place, creators };
    let mut result = fit_rows(shown.iter().map(|prompt| rows.row_of(prompt)).collect());
    if elsewhere > 0 {
        set(&mut result, "sharedElsewhere", elsewhere);
    }
    Ok(result)
}

// update_saved_prompts

rt::string_enum! {
    enum Action { Create = "create", Update = "update", Delete = "delete" }
}

#[derive(Deserialize)]
struct UpdateArgs {
    action: Action,
    id: Option<String>,
    title: Option<String>,
    body: Option<String>,
    description: Option<String>,
    tags: Option<Vec<String>>,
    project: Option<String>,
    global: Option<bool>,
    pinned: Option<bool>,
}

fn check_action(args: &UpdateArgs, external: bool) -> Result<()> {
    let refuse = |message: &str| Err(tool_error("INVALID_ARGUMENT", format!("update_saved_prompts {}: {message}", args.action)));
    let global = args.global == Some(true);
    if args.action == Action::Create {
        if args.id.is_some() {
            return refuse("takes no id.");
        }
        if args.title.is_none() || args.body.is_none() {
            return refuse("needs title and body.");
        }
        if global && args.project.is_some() {
            return refuse("pass project or global, not both.");
        }
        if external && !global && args.project.is_none() {
            return refuse("pass project, or global: true.");
        }
        return Ok(());
    }
    if args.id.is_none() {
        return refuse("needs id.");
    }
    if args.global.is_some() {
        return refuse("takes no global: name a project prompt's project.");
    }
    let edits = args.title.is_some() || args.body.is_some() || args.description.is_some() || args.tags.is_some() || args.pinned.is_some();
    if args.action == Action::Delete && edits {
        return refuse("takes only id and project.");
    }
    if args.action == Action::Update && !edits {
        return refuse("needs title, body, description, tags or pinned.");
    }
    Ok(())
}

/// The prompt an update or delete names, with the workflows using it now (the reference index), or unknown.
struct Target {
    place: Place,
    prompt: Option<SavedPrompt>,
    /// The index could not tell which workflows use it: treated as used.
    uses_unknown: bool,
}

async fn target_of(args: &UpdateArgs, ctx: &ScopeContext) -> Result<Target> {
    if args.action == Action::Create {
        if args.global == Some(true) {
            return Ok(Target { place: Place::default(), prompt: None, uses_unknown: false });
        }
        let place = place_of(args.project.as_deref(), ctx).await?;
        // A chat with no project of its own never makes a global prompt by omission.
        if place.project_path.is_none() {
            let message = "update_saved_prompts create: this chat has no project; pass project, or global: true.";
            return Err(tool_error("INVALID_ARGUMENT", message));
        }
        return Ok(Target { place, prompt: None, uses_unknown: false });
    }
    // External callers naming no project look among the global prompts.
    let place = place_of(args.project.as_deref(), ctx).await?;
    let found = find_prompt(&*ctx.api, &place, args.id.as_deref().unwrap_or_default()).await?;
    let uses = workflows_referencing_prompt(&*ctx.api, &found.id).await?;
    let uses_unknown = uses.is_none();
    let used = uses.unwrap_or_default().into_iter().map(|r#use| SavedPromptWorkflowUse {
        workflow_id: r#use.workflow_id,
        name: r#use.name,
        workspace: r#use.workspace,
    });
    let used: Vec<SavedPromptWorkflowUse> = used.collect();
    Ok(Target { place, prompt: Some(SavedPrompt { used_by_workflows: (!used.is_empty()).then_some(used), ..found }), uses_unknown })
}

/// What the call claims: a create, the project it is made in; an edit, the prompt's first checkout.
async fn claim_of(api: &dyn DaemonApi, place: &Place, prompt: Option<&SavedPrompt>) -> ScopeClaim {
    match prompt {
        None => ScopeClaim { projects: place.project_path.iter().cloned().collect(), ..Default::default() },
        Some(prompt) => claimed_of(origin_of(api, prompt).await),
    }
}

fn created_by_text(prompt: &SavedPrompt) -> String {
    let Some(created_by) = prompt.created_by.as_ref().filter(|_| is_agent_created(prompt)) else { return "Created by you.".to_owned() };
    let chat = json::non_empty(created_by.title.as_deref()).map(|title| format!(" in the chat \"{title}\"")).unwrap_or_default();
    format!("Created by {}{chat}.", agent_label(created_by.agent.as_deref()))
}

/// The ids of the workflows using `prompt`, sorted.
fn sorted_uses(prompt: &SavedPrompt) -> Vec<String> {
    let mut ids: Vec<String> = workflows_of(prompt).iter().map(|r#use| r#use.workflow_id.clone()).collect();
    sort::sort(&mut ids);
    ids
}

/// Pins of what a card showed about `prompt`: its revision (`updatedAt`) and the workflows using it (`unknown`: could not tell).
fn pins_of(prompt: &SavedPrompt, uses_unknown: bool) -> IndexMap<String, String> {
    [
        (format!("savedPrompt:{}:updatedAt", prompt.id), prompt.updated_at.clone()),
        (format!("savedPrompt:{}:workflows", prompt.id), if uses_unknown { "unknown".to_owned() } else { sorted_uses(prompt).join(",") }),
    ]
    .into()
}

/// " — shared by every checkout of <repo>" for a repository prompt.
fn shared_by(repo_key: Option<&str>) -> String {
    json::non_empty(repo_key).map(|key| format!(" — shared by every checkout of {key}")).unwrap_or_default()
}

/// The card (§7.1 "saved prompt edit: title/body diff, and the workflows that reference it").
async fn preview(args: UpdateArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let api = &*ctx.api;
    let agent = agent_label(ctx.caller.thread().map(|caller| caller.agent_id.as_str()));
    let Target { place, prompt, uses_unknown } = target_of(&args, &ctx).await?;
    let Some(prompt) = prompt else {
        let title = args.title.unwrap_or_default();
        let (r#where, scope_label) = if place.project_path.is_some() {
            let (_, repo_key) = listing(api, &place, Listed::ReadOnly).await?;
            (format!(" in {}", place.label), format!("Project {}{}", place.label, shared_by(repo_key.as_deref())))
        } else {
            (" for every project".to_owned(), "Global — every project".to_owned())
        };
        return Ok(ApprovalPreview {
            title: format!("{agent} wants to save the prompt \"{title}\"{}", r#where),
            scope_label,
            sections: vec![
                untitled_fields(prompt_fields(&title, args.description.as_deref().unwrap_or_default(), args.tags.as_deref().unwrap_or_default())),
                plain_code("Body", args.body.unwrap_or_default()),
            ],
            ..Default::default()
        });
    };
    let origin = origin_of(api, &prompt).await;
    let uses = workflows_of(&prompt);
    let deletes = args.action == Action::Delete;
    let mut sections: Vec<ApprovalPreviewSection> = vec![];
    if let Origin::Unknown { label, .. } = &origin {
        sections.push(caution(format!("This prompt was first saved in {label}, which is no longer a project: where it belongs cannot be checked.")));
    }
    if uses_unknown {
        sections.push(caution(
            "Orquester could not check which workflows use this prompt (a workflow definition it cannot read may), so it is treated as used by a workflow.",
        ));
    }
    if !uses.is_empty() {
        let who = if uses.len() == 1 { "A workflow runs".to_owned() } else { format!("{} workflows run", uses.len()) };
        let effect = if deletes { "deleting it breaks their agent blocks" } else { "the change applies to their next runs" };
        sections.push(ApprovalPreviewSection::Warning { level: ApprovalPreviewWarningLevel::Danger, text: format!("{who} this prompt: {effect}.") });
        let item = |r#use: &SavedPromptWorkflowUse| ApprovalPreviewChange {
            label: r#use.name.clone(),
            change: ApprovalPreviewChangeKind::Changed,
            detail: Some(r#use.workflow_id.clone()),
        };
        sections.push(ApprovalPreviewSection::Changes { title: "Workflows that use it".to_owned(), items: uses.iter().map(item).collect() });
    }
    sections.push(text(created_by_text(&prompt)));
    if deletes {
        sections.push(untitled_fields(prompt_fields(&prompt.title, &prompt.description, &prompt.tags)));
        sections.push(plain_code("Body (deleted)", &prompt.body));
    } else {
        sections.extend(edit_sections(&args, &prompt));
    }
    Ok(ApprovalPreview {
        title: format!("{agent} wants to {} the saved prompt \"{}\"", if deletes { "delete" } else { "edit" }, prompt.title),
        family: edit_kind(&prompt, uses_unknown).admin_family,
        scope_label: scope_label_of(&origin, &prompt),
        sections,
        pins: Some(pins_of(&prompt, uses_unknown)),
        workflow_referenced_prompt: (!uses.is_empty() || uses_unknown).then_some(true),
        ungrantable: matches!(origin, Origin::Unknown { .. }).then_some(true),
        ..Default::default()
    })
}

/// What an update changes.
fn edit_sections(args: &UpdateArgs, prompt: &SavedPrompt) -> Vec<ApprovalPreviewSection> {
    let or_dash = |text: String| if text.is_empty() { "—".to_owned() } else { text };
    let mut sections = vec![];
    if let Some(title) = args.title.as_deref().map(str16::trim).filter(|title| *title != prompt.title) {
        sections.push(diff("Title", unified_diff(&prompt.title, title, "title")));
    }
    if let Some(body) = args.body.as_ref().filter(|body| **body != prompt.body) {
        sections.push(diff("Body", unified_diff(&prompt.body, body, "body")));
    }
    let mut rows = vec![];
    if let Some(description) = args.description.as_deref().map(str16::trim).filter(|description| *description != prompt.description) {
        rows.push(row("Description (before)", or_dash(prompt.description.clone())));
        rows.push(row("Description (after)", or_dash(description.to_owned())));
    }
    if let Some(tags) = &args.tags {
        rows.push(row("Tags (before)", or_dash(prompt.tags.join(", "))));
        rows.push(row("Tags (after)", or_dash(tags.join(", "))));
    }
    if let Some(pinned) = args.pinned {
        rows.push(row("Pinned", if pinned { "yes" } else { "no" }));
    }
    if !rows.is_empty() {
        sections.push(fields("Other changes", rows));
    } else if args.title.is_none() && args.body.is_none() {
        sections.push(text("No visible change."));
    }
    sections
}

/// The card's scope: the prompt's first checkout (or global), and, for a repository prompt, that every checkout shares it.
fn scope_label_of(origin: &Origin, prompt: &SavedPrompt) -> String {
    let checkout = match origin {
        Origin::Global => return "Global — every project".to_owned(),
        Origin::Project { label, .. } => label.clone(),
        Origin::Unknown { label, .. } => format!("{label} (no longer a project)"),
    };
    format!("Project {checkout}{}", shared_by(prompt.repo_key.as_ref().and_then(Option::as_deref)))
}

fn prompt_fields(title: &str, description: &str, tags: &[String]) -> Vec<ApprovalPreviewFieldRow> {
    let mut rows = vec![row("Title", title)];
    if !description.is_empty() {
        rows.push(row("Description", description));
    }
    if !tags.is_empty() {
        rows.push(row("Tags", tags.join(", ")));
    }
    rows
}

/// Before writing, the prompt as it is NOW (`target`, read once by `run`): the project it belongs to must still be the one `scope`
/// claimed (the gate judged that one), else `PREVIEW_STALE`; a chat call that passed no card must still be an Act (a workflow may have
/// started using the prompt since `scope`); a carded or granted one must match what the card showed (§7.2).
async fn recheck(target: &Target, ctx: &CallContext) -> Result<()> {
    if ctx.caller.is_external() {
        return Ok(());
    }
    let Target { place, prompt, uses_unknown } = target;
    let shown = |prompt: &SavedPrompt| format!("saved prompt \"{}\"", clip_text(&prompt.title, 80));
    if let Some(scope) = &ctx.scope
        && !same_claim(&claim_of(&*ctx.api, place, prompt.as_ref()).await, scope)
    {
        let what = prompt.as_ref().map_or_else(|| "of the new prompt".to_owned(), |prompt| format!("the {} belongs to", shown(prompt)));
        let message = format!("The project {what} changed after the check; nothing was done. Call update_saved_prompts again.");
        return Err(tool_error("PREVIEW_STALE", message));
    }
    let Some(prompt) = prompt else { return Ok(()) };
    if let Some(approval) = &ctx.approval {
        let now = pins_of(prompt, *uses_unknown);
        if approval.pins.iter().flatten().any(|(key, value)| now.get(key) != Some(value)) {
            return Err(tool_error("PREVIEW_STALE", format!("The {} changed after the card opened; nothing was done.", shown(prompt))));
        }
        return Ok(());
    }
    if edit_kind(prompt, *uses_unknown).tier != Tier::Act {
        let why = "changed meanwhile (a workflow uses it now): changing it needs the user's approval. Call update_saved_prompts again.";
        return Err(tool_error("PERMISSION_DENIED", format!("The {} {why}", shown(prompt))));
    }
    Ok(())
}

fn update_saved_prompts() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "update_saved_prompts".to_owned(),
        title: "Change saved prompts".to_owned(),
        description: "Create, update or delete a prompt in the user's saved-prompt library (right rail). create: title + body (+ description, tags), in `project` or `global`. update `id`: any of title, body, description, tags. delete `id`.".to_owned(),
        input: z::shape([
            ("action", z::enum_(Action::ALL.iter().map(|action| action.as_str()))),
            ("id", z::string().min(1).optional().describe("The prompt's id (list_saved_prompts), for update and delete.")),
            ("title", z::string().min(1).max(SAVED_PROMPT_TITLE_MAX).optional()),
            (
                "body",
                z::string()
                    .min(1)
                    .max(SAVED_PROMPT_BODY_MAX)
                    .optional()
                    .describe("The template text; {project}, {branch}, {diff}, {date}… render when it is used."),
            ),
            ("description", z::string().max(SAVED_PROMPT_DESCRIPTION_MAX).optional().describe("One line under the title.")),
            ("tags", z::array(z::string().max(SAVED_PROMPT_TAG_MAX)).max(SAVED_PROMPT_TAGS_MAX).optional()),
            (
                "project",
                z::string()
                    .min(1)
                    .optional()
                    .describe("create: its project. update/delete: a project prompt's project. \"<workspace>/<project>\" or a path."),
            ),
            ("global", z::boolean().optional().describe("create: global, offered in every project.")),
            (
                "pinned",
                z::boolean().optional().describe("Pin it to the top of the library. An agent-created prompt can be pinned only by the user."),
            ),
            ("reason", z::string().max(TOOL_APPROVAL_REASON_MAX_CHARS).optional().describe("Why, shown on the approval card.")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Notes,
        // The stored prompt decides (agent-made, used by a workflow): `scope` looks it up and resolves the call's tier and family on
        // the claim. Fail closed when unknown: Admin `workflows`, never grantable.
        tier: PerCall::by(|args: &UpdateArgs, scope| match (args.action, &scope.resolved) {
            (Action::Create, _) => Tier::Act,
            (_, Some(resolved)) => resolved.tier,
            (_, None) => Tier::Admin,
        }),
        annotations: closed_world(ToolAnnotations {
            read_only_hint: Some(false),
            destructive_hint: Some(true),
            idempotent_hint: Some(false),
            open_world_hint: None,
        }),
        result_kind: ToolResultKind::Json,
    };
    let scope = async |args: UpdateArgs, ctx: ScopeContext| {
        check_action(&args, ctx.caller.is_external())?;
        let Target { place, prompt, uses_unknown } = target_of(&args, &ctx).await?;
        let claimed = claim_of(&*ctx.api, &place, prompt.as_ref()).await;
        Ok(ScopeClaim { writes: true, resolved: prompt.map(|prompt| edit_kind(&prompt, uses_unknown)), ..claimed })
    };
    let family = |_: &UpdateArgs, scope: &ScopeClaim| scope.resolved.and_then(|resolved| resolved.admin_family).unwrap_or(AdminFamily::Workflows);
    let tool = OrquesterTool::new(spec, scope, run_update_saved_prompts)
        .with_chat_note("Prompts you create are marked agent-made; you can't pin. A project prompt belongs to its projectPath, even when another checkout lists it. Editing or deleting a prompt no agent made, one in usedByWorkflows, or another project's needs the user's approval.")
        .with_external_note("update and delete look for a project prompt in `project` (else among the global ones). _meta tier admin is the widest: in Orquester chats create and edits of agent-made prompts are act.")
        .with_external_only_input(&["pinned"])
        .with_admin_family(PerCall::by(family))
        .with_approval(preview);
    define_tool(tool)
}

/// `{ prompt }` as a write answers it: its row, with the body.
async fn written(prompt: SavedPrompt, place: &Place, ctx: &CallContext) -> Map<String, Value> {
    let creators = creator_filter(&*ctx.api, &ctx.caller, std::slice::from_ref(&prompt)).await;
    let rows = Rows { include_body: true, caller: &ctx.caller, workspaces_dir: ctx.api.workspaces_dir(), place, creators };
    let mut result = Map::new();
    set(&mut result, "prompt", rows.row_of(&prompt));
    result
}

async fn run_update_saved_prompts(args: UpdateArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    check_action(&args, ctx.caller.is_external())?;
    // One read of the prompt and its uses: what the recheck judged is what is written.
    let target = target_of(&args, &ctx).await?;
    recheck(&target, &ctx).await?;
    let Target { place, prompt, uses_unknown } = target;
    let Some(prompt) = prompt else {
        let body = CreateSavedPromptRequest {
            title: args.title.unwrap_or_default(),
            body: args.body.unwrap_or_default(),
            project_path: place.project_path.clone(),
            description: args.description,
            tags: args.tags,
            pinned: args.pinned,
        };
        let opts = DaemonRequestOptions { body: Some(json::to_value(&body)), ..Default::default() };
        let made = json::from_value(accepted(api.request(DaemonMethod::Post, ROUTE, opts).await?)?)?;
        return Ok(written(made, &place, &ctx).await);
    };
    // The uses this call was judged on (its card's, or the Act the recheck confirmed), re-checked by the store in the write's own step:
    // a workflow that started using the prompt meanwhile refuses the write. Unknown uses were judged unknown (Admin `workflows`, the
    // user approved so): none sent.
    let expected = (!ctx.caller.is_external() && !uses_unknown).then(|| sorted_uses(&prompt));
    let path = format!("{ROUTE}/{}", encode_uri_component(&prompt.id));
    let write = |res: DaemonResponse| {
        if res.status == 409 && json::get_str(&res.body, &["code"]) == Some(SAVED_PROMPT_WORKFLOW_USES_CHANGED) {
            let title = clip_text(&prompt.title, 80);
            let why = "changed after the check; nothing was done. Call update_saved_prompts again.";
            return Err(tool_error("PREVIEW_STALE", format!("The workflows that use the saved prompt \"{title}\" {why}")));
        }
        accepted(res)
    };
    if args.action == Action::Delete {
        let query = expected.map(|ids| [("expectWorkflowUses".to_owned(), ids.join(","))].into());
        write(api.request(DaemonMethod::Delete, &path, DaemonRequestOptions { query, ..Default::default() }).await?)?;
        let mut result = Map::new();
        set(&mut result, "deleted", true);
        set(&mut result, "id", &prompt.id);
        return Ok(result);
    }
    let patch = UpdateSavedPromptRequest {
        title: args.title,
        body: args.body,
        description: args.description,
        tags: args.tags,
        project_path: None,
        pinned: args.pinned,
        expect_workflow_uses: expected,
    };
    let opts = DaemonRequestOptions { body: Some(json::to_value(&patch)), ..Default::default() };
    let mut updated: SavedPrompt = json::from_value(write(api.request(DaemonMethod::Put, &path, opts).await?)?)?;
    if prompt.used_by_workflows.is_some() {
        updated.used_by_workflows = prompt.used_by_workflows;
    }
    if uses_unknown {
        updated.uses_unknown = Some(true);
    }
    Ok(written(updated, &place, &ctx).await)
}

// A unified diff for the card (complete: every changed line is shown)

/// A line kept (' '), removed ('-') or added ('+').
type Op<'l> = (char, &'l str);

fn line_ops<'l>(a: &[&'l str], b: &[&'l str]) -> Vec<Op<'l>> {
    let start = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let tail = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (head, rest) = a.split_at(start);
    let (mid_a, tail) = rest.split_at(rest.len() - tail);
    let mid_b = &b[start..b.len() - tail.len()];
    let marked = |op: char, lines: &[&'l str]| -> Vec<Op<'l>> { lines.iter().map(|line| (op, *line)).collect() };
    let mut ops = marked(' ', head);
    let (mut i, mut j) = (0, 0);
    if !mid_a.is_empty() && !mid_b.is_empty() && (mid_a.len() + 1) * (mid_b.len() + 1) <= LCS_MAX_CELLS {
        let width = mid_b.len() + 1;
        let mut table = vec![0u32; (mid_a.len() + 1) * width];
        for i in (0..mid_a.len()).rev() {
            for j in (0..mid_b.len()).rev() {
                let (below, right) = (table[(i + 1) * width + j], table[i * width + j + 1]);
                table[i * width + j] = if mid_a[i] == mid_b[j] { table[(i + 1) * width + j + 1] + 1 } else { below.max(right) };
            }
        }
        while i < mid_a.len() && j < mid_b.len() {
            if mid_a[i] == mid_b[j] {
                ops.push((' ', mid_a[i]));
                i += 1;
                j += 1;
            } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
                ops.push(('-', mid_a[i]));
                i += 1;
            } else {
                ops.push(('+', mid_b[j]));
                j += 1;
            }
        }
    }
    ops.extend(marked('-', &mid_a[i..]));
    ops.extend(marked('+', &mid_b[j..]));
    ops.extend(marked(' ', tail));
    ops
}

/// `before` → `after` as a unified diff with 3 lines of context, labelled `name`.
fn unified_diff(before: &str, after: &str, name: &str) -> String {
    let (before, after): (Vec<&str>, Vec<&str>) = (before.split('\n').collect(), after.split('\n').collect());
    let ops = line_ops(&before, &after);
    let count = |ops: &[Op], other: char| ops.iter().filter(|(op, _)| *op != other).count();
    let mut out = vec![format!("--- a/{name}"), format!("+++ b/{name}")];
    let mut index = 0;
    while index < ops.len() {
        if ops[index].0 == ' ' {
            index += 1;
            continue;
        }
        // One hunk: from CONTEXT lines before this change to CONTEXT lines after the last change it absorbs.
        let from = index.saturating_sub(CONTEXT);
        let mut to = index;
        for (k, (op, _)) in ops.iter().enumerate().skip(index) {
            if *op != ' ' {
                to = k;
            } else if k - to > 2 * CONTEXT {
                break;
            }
        }
        let end = ops.len().min(to + CONTEXT + 1);
        let hunk = &ops[from..end];
        let range = |other: char| {
            let (lines_before, lines) = (count(&ops[..from], other), count(hunk, other));
            format!("{},{lines}", if lines == 0 { lines_before } else { lines_before + 1 })
        };
        out.push(format!("@@ -{} +{} @@", range('+'), range('-')));
        out.extend(hunk.iter().map(|(op, line)| format!("{op}{line}")));
        index = end;
    }
    out.join("\n")
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([list_saved_prompts(), update_saved_prompts()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn saved_prompts_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "saved_prompts_test.rs"]
mod saved_prompts_test;
