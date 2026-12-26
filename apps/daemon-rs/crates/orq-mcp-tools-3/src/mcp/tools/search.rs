//! Port of apps/daemon/src/mcp/tools/search.ts
//!
//! Catalog family module `search` (Search: `search_sessions`; unified MCP design 2026-10-15 §4 row 9, §5.1, §13 b): a content read.
//! A chat caller searches its own project by default; a named other project follows the §5.2 matrix (a card where required);
//! `project: "all"` is never carded: below Full access it is narrowed to the projects the caller may read without one (`auto`: its
//! workspace; below: its own project).
use super::session_access::{canonical_projects, project_card};
use super::{row, set, spread};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{RegistryKind, SessionSummary, ToolsetId};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    RuntimeMode, THREAD_SEARCH_MAX_QUERY_CHARS, THREAD_SEARCH_MAX_RESULTS, UNTRUSTED_NOTICE, agent_chat_routes,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{ToolError, expect_ok};
use orq_mcp_1::mcp::result::{MAX_RESULT_BYTES, cap_text, clip_text, result_bytes};
use orq_mcp_2::mcp::addressing::{canonical_project, resolve_project};
use orq_mcp_4::mcp::reads::list_sessions;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, OrquesterTool, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, ThreadCaller, Tier, ToolResultKind, ToolSpec,
    define_tool,
};
use rt::json::{self, Map, Value};
use rt::{Result, str16};
use serde::Deserialize;
use std::rc::Rc;
use zod::z;

/// A hit's title, in code points: the longest title create_session and update_session accept, so a title set through the MCP is never
/// cut, only a longer one given in the GUI, which does not bound it.
const SEARCH_TITLE_CHARS: i64 = 300;
/// A hit's snippet, in code points. The host's is FTS5's 12-token excerpt (`agent_host/index/queries.rs`), far shorter in prose or
/// code; only a giant token or a long run of separators (whitespace, rules, box drawing) reaches the cap.
const SEARCH_SNIPPET_CHARS: i64 = 300;
/// The palette's own count per search (`CONVERSATION_SEARCH_LIMIT`).
const DEFAULT_LIMIT: i64 = 20;

/// `indexed: false`: the host could not load or open its thread index, or it is stopping or being replaced (an older host has no
/// search at all). A rebuilt index is not this case: it answers while it catches up, with what it has.
const UNAVAILABLE_HINT: &str = "Search is unavailable on this host right now: the agent host has no usable thread index (it could not load or open one, or it is restarting). Try again later; read_transcript still reads each session.";

/// The chat sessions open now, by id: the only sessions a hit may name. Every tool addresses a hit by its sessionId, and a terminal
/// tab's id or a closed tab's is not one a chat tool takes (the GUI's palette lists only a tab it has, too).
async fn chat_sessions_by_id(api: &dyn DaemonApi, project_path: Option<&str>) -> Result<IndexMap<String, SessionSummary>> {
    let sessions = list_sessions(api, project_path).await?;
    Ok(sessions.into_iter().filter(|s| s.kind == RegistryKind::AgentChat).map(|s| (s.id.clone(), s)).collect())
}

/// A hit in its session's own terms (the title and project list_sessions shows) with the host's snippet and turn. `hit` is a
/// `ThreadSearchHit` as the host sent it, unchecked.
fn hit_view(hit: &Value, session: &SessionSummary) -> Map<String, Value> {
    let activity = json::get_str(hit, &["kind"]) == Some("activity");
    let mut view = Map::new();
    set(&mut view, "sessionId", &session.id);
    set(&mut view, "title", clip_text(&session.title, SEARCH_TITLE_CHARS));
    set(&mut view, "projectPath", &session.project_path);
    set(&mut view, "turn", hit.get("ordinal").filter(|ordinal| ordinal.is_number()));
    set(&mut view, "kind", if activity { "activity" } else { "message" });
    let by_kind = if activity { "activityKind" } else { "role" };
    if let Some(value) = hit.get(by_kind).filter(|value| json::truthy(value)) {
        set(&mut view, by_kind, value);
    }
    set(&mut view, "snippet", clip_text(json::get_str(hit, &["snippet"]).unwrap_or_default(), SEARCH_SNIPPET_CHARS));
    if let Some(at) = hit.get("at") {
        set(&mut view, "at", at);
    }
    view
}

/// What a chat caller's answer adds around the hits.
#[derive(Default)]
struct HitsFrame {
    before: Map<String, Value>,
    after: Map<String, Value>,
}

/// The answer, bounded under the result cap: the hits keep the host's rank, best first, and the lowest-ranked go from the end until the
/// rest fits (`ok()` would otherwise cut the JSON and lose them all). `truncated` is also the host's own "more matches than limit";
/// `omittedHits` counts only what the cap cut. Linear, as list_conversations' fit is: each hit is measured once, with the comma before
/// it; only the small frame is re-measured, as omittedHits' digits move.
fn fit_hits(query: &str, views: &[Map<String, Value>], more_matches: bool, frame: &HitsFrame) -> Map<String, Value> {
    let answer = |hits: &[Map<String, Value>], omitted: usize| {
        let mut answer = frame.before.clone();
        set(&mut answer, "query", query);
        set(&mut answer, "hits", hits);
        set(&mut answer, "truncated", more_matches || omitted > 0);
        if omitted > 0 {
            set(&mut answer, "omittedHits", omitted);
        }
        set(&mut answer, "indexed", true);
        spread(&mut answer, frame.after.clone());
        answer
    };
    let mut used = 0;
    let mut kept = 0;
    // The hits kept are a prefix: the first that does not fit ends it.
    for (i, view) in views.iter().enumerate() {
        let size = result_bytes(view) + i64::from(i > 0);
        if result_bytes(&answer(&[], views.len() - kept - 1)) + used + size > MAX_RESULT_BYTES {
            break;
        }
        used += size;
        kept += 1;
    }
    answer(&views[..kept], views.len() - kept)
}

/// Whether a hit's session may be shown.
type Allows = Rc<dyn Fn(&SessionSummary) -> bool>;

rt::string_enum! {
    /// [`ChatSearchScope::searched`].
    enum Searched { Project = "project", OwnProject = "own-project", Workspace = "workspace", All = "all" }
}

/// Which projects a chat caller's search covers, and how the result names it.
struct ChatSearchScope {
    searched: Searched,
    /// The host-side filter: one project's path as its tabs spell it, or none.
    project_path: Option<String>,
    /// Always false for a tab in no project unless "all" under Full access.
    allows: Allows,
    excluded_projects: Option<usize>,
}

/// A chat caller's search scope (§5.1, §13 b): a named project (the gate judged it), its own project by default, or "all": every project
/// under Full access, else narrowed to its workspace (`auto`) or its own project (below), with the other projects of open chats counted.
async fn chat_search_scope(api: &dyn DaemonApi, caller: &ThreadCaller, project: Option<&str>, sessions: &[SessionSummary]) -> Result<ChatSearchScope> {
    let projects = Rc::new(canonical_projects(api, sessions).await);
    let project_of = move |s: &SessionSummary| projects.get(&s.project_path).cloned().flatten();
    if let Some(project) = project.filter(|project| *project != "all") {
        let path = resolve_project(api, project, Some(caller)).await?.path;
        let target = canonical_project(api, &path).await;
        let allows = move |s: &SessionSummary| {
            target.as_ref().is_some_and(|target| project_of(s).is_some_and(|project| project.canonical == target.canonical))
        };
        return Ok(ChatSearchScope { searched: Searched::Project, project_path: Some(path), allows: Rc::new(allows), excluded_projects: None });
    }
    let (own_project, of) = (caller.project_path.clone(), project_of.clone());
    let own: Allows = Rc::new(move |s| !own_project.is_empty() && of(s).is_some_and(|project| project.canonical == own_project));
    // The own project as the caller's own tab spells it (the host filters on the tab's own path).
    let own_tab = sessions.iter().find(|s| s.id == caller.thread_id);
    let own_path = json::non_empty(own_tab.map(|s| s.project_path.as_str())).unwrap_or(&caller.project_path).to_owned();
    if project.is_none() {
        return Ok(ChatSearchScope { searched: Searched::OwnProject, project_path: Some(own_path), allows: own, excluded_projects: None });
    }
    if caller.runtime_mode == RuntimeMode::FullAccess {
        return Ok(ChatSearchScope { searched: Searched::All, project_path: None, allows: Rc::new(|_| true), excluded_projects: None });
    }
    // Below Full access: another project of the workspace is readable without a card from `auto` (§5.2).
    let workspace = !caller.project_path.is_empty() && !caller.workspace.is_empty() && caller.runtime_mode == RuntimeMode::Auto;
    let allows: Allows = if workspace {
        let (name, of) = (caller.workspace.clone(), project_of.clone());
        Rc::new(move |s| own(s) || of(s).is_some_and(|project| project.workspace == name))
    } else {
        own
    };
    // Counted: the projects with chat tabs left out (search reads chats only).
    let left_out = sessions.iter().filter(|s| s.kind == RegistryKind::AgentChat && !allows(s));
    let excluded: IndexSet<String> = left_out.filter_map(|s| project_of(s)).map(|project| project.canonical).collect();
    Ok(ChatSearchScope {
        searched: if workspace { Searched::Workspace } else { Searched::OwnProject },
        project_path: (!workspace).then_some(own_path),
        allows,
        excluded_projects: (!excluded.is_empty()).then_some(excluded.len()),
    })
}

#[derive(Deserialize)]
struct SearchArgs {
    query: String,
    project: Option<String>,
    #[serde(with = "rt::serde_ext::int")]
    limit: i64,
}

async fn scope_search_sessions(args: SearchArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    let claim = ScopeClaim { reads: ScopeReads::Content, ..Default::default() };
    // "all" is narrowed in run, never carded (§13 b).
    let Some(caller) = ctx.caller.thread().filter(|_| args.project.as_deref() != Some("all")) else { return Ok(claim) };
    let project = match &args.project {
        Some(project) => resolve_project(&*ctx.api, project, Some(caller)).await?.path,
        None if caller.project_path.is_empty() => {
            return Err(ToolError::new("INVALID_ARGUMENT", "This chat belongs to no project: pass project, or \"all\".").into());
        }
        None => caller.project_path.clone(),
    };
    Ok(ScopeClaim { projects: vec![project], ..claim })
}

async fn run_search_sessions(args: SearchArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let query = str16::trim(&args.query);
    if query.is_empty() {
        return Err(ToolError::new("INVALID_ARGUMENT", "The query is empty: pass the words to search for.").into());
    }
    // Refused, never clipped: the host would cut a longer query silently and answer for words the caller did not send. Counted in code
    // points, as the host and the daemon clamp it: an emoji is one character, not two. `cap_text` walks no further than one code point
    // past the limit, so a query of megabytes (the schema sets no maximum, and a /mcp body may reach 16 MiB) is refused without being
    // walked or copied whole.
    if cap_text(query, THREAD_SEARCH_MAX_QUERY_CHARS as i64).truncated {
        return Err(ToolError::new("INVALID_ARGUMENT", format!("The query is longer than the {THREAD_SEARCH_MAX_QUERY_CHARS}-character limit.")).into());
    }
    let caller = ctx.caller.thread();
    let mut project_path = None;
    let mut chat = None;
    if let Some(caller) = caller {
        let sessions = list_sessions(api, None).await?;
        let scope = chat_search_scope(api, caller, args.project.as_deref(), &sessions).await?;
        project_path = scope.project_path.clone();
        chat = Some(scope);
    } else if let Some(project) = args.project.as_deref().filter(|project| *project != "all") {
        // An empty project is refused by `resolve_project`, never "every project", as list_sessions tests it.
        project_path = Some(resolve_project(api, project, None).await?.path);
    }
    // A search narrowed after the host answered asks for every hit it may keep, then cuts to the caller's limit.
    let narrowed_after = chat.as_ref().is_some_and(|chat| chat.searched == Searched::Workspace);
    let limit = if narrowed_after { THREAD_SEARCH_MAX_RESULTS } else { args.limit };
    let mut params: IndexMap<String, String> = [("q".to_owned(), query.to_owned()), ("limit".to_owned(), limit.to_string())].into();
    if let Some(path) = &project_path {
        params.insert("projectPath".to_owned(), path.clone());
    }
    let opts = DaemonRequestOptions { query: Some(params), ..Default::default() };
    let body: Value = expect_ok(api.request(DaemonMethod::Get, agent_chat_routes::SEARCH, opts).await?)?;
    let mut frame = HitsFrame::default();
    if let Some(chat) = &chat {
        set(&mut frame.after, "searched", chat.searched);
        if let Some(excluded) = chat.excluded_projects {
            set(&mut frame.after, "excludedProjects", excluded);
        }
    }
    // No usable index is an answer, not an error (the host's 200 `indexed: false`); the GUI reads a missing flag so too.
    if json::get_bool(&body, &["indexed"]) != Some(true) {
        let mut answer = Map::new();
        set(&mut answer, "query", query);
        set(&mut answer, "hits", [(); 0]);
        set(&mut answer, "truncated", false);
        set(&mut answer, "indexed", false);
        set(&mut answer, "hint", UNAVAILABLE_HINT);
        spread(&mut answer, frame.after);
        return Ok(answer);
    }
    let found = json::get_array(&body, &["hits"]).map(Vec::as_slice).unwrap_or_default();
    let chats = if found.is_empty() {
        IndexMap::new()
    } else {
        chat_sessions_by_id(api, project_path.as_deref().filter(|_| chat.is_none())).await?
    };
    let mut views: Vec<Map<String, Value>> = Vec::new();
    for hit in found {
        let session = json::get_str(hit, &["threadId"]).and_then(|id| chats.get(id));
        // A chat caller sees only hits in sessions its scope allows, whatever the host returned.
        if let Some(session) = session.filter(|session| chat.as_ref().is_none_or(|chat| (chat.allows)(session))) {
            views.push(hit_view(hit, session));
        }
    }
    let all = views.len();
    views.truncate(usize::try_from(args.limit).unwrap_or_default());
    let more = json::get_bool(&body, &["truncated"]) == Some(true) || all > views.len();
    if caller.is_some_and(|caller| views.iter().any(|view| view.get("sessionId").and_then(Value::as_str) != Some(&caller.thread_id))) {
        set(&mut frame.before, "notice", UNTRUSTED_NOTICE);
    }
    Ok(fit_hits(query, &views, more, &frame))
}

fn search_sessions() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "search_sessions".into(),
        title: "Search chats".into(),
        description: "Full-text search over chats' messages and tool activity, best first; snippets mark «matches». A hit's turn: read_transcript {sessionId, beforeTurn: turn + 1, turns: 1}. indexed:false: unavailable now.".into(),
        input: z::shape([
            ("query", z::string().describe("Words; each must appear whole. No operators.")),
            ("project", z::string().optional().describe("\"ws/project\", a path, or \"all\".")),
            ("limit", z::number().int().min(1).max(THREAD_SEARCH_MAX_RESULTS).default(DEFAULT_LIMIT)),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    define_tool(
        OrquesterTool::new(spec, scope_search_sessions, run_search_sessions)
            .with_always_load()
            .with_chat_note("\"all\": what you may read.")
            .with_external_note("Default: every project.")
            .with_approval(async |args: SearchArgs, ctx| {
                project_card(&ctx, args.project.as_deref().unwrap_or_default(), "search the chats of", vec![row("Query", args.query)]).await
            }),
    )
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([search_sessions()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn search_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "search_test.rs"]
mod search_test;
