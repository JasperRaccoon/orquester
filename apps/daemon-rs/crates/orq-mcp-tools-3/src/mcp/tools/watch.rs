//! Port of apps/daemon/src/mcp/tools/watch.ts
//!
//! Catalog family module `watch` (Waiting: `wait_for_session`; unified MCP design 2026-10-15 §4 row 14, §8.1, §13 a, §13 d) for both
//! audiences. Content rights, the scope claim, the chat result frame and the Attention Center order are `session_access.rs`'s.
use super::session_access::{
    SessionCardMore, agent_label, by_attention, chat_thread_ref, has_content_rights, session_card, session_claim, thread_caller,
};
use super::{object_of, row, set, spread};
use indexmap::{IndexMap, IndexSet};
use orq_agent_chat_2::agent_chat::waits::register_wait;
use orq_api_5::api_pkg::{ApprovalPreviewSection, SessionSummary, ToolsetId};
use orq_api_agent_chat_13::api_pkg::agent_chat::UNTRUSTED_NOTICE;
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text};
use orq_mcp_2::mcp::addressing::{canonical_project, resolve_project};
use orq_mcp_4::mcp::reads::{find_session, list_sessions};
use orq_mcp_4::mcp::views::{CONTENT_OMITTED_HINT, SessionView, build_view_context, session_view};
use orq_mcp_5::mcp::wait::{
    WaitForAttentionOptions, WaitWhileWorkingOptions, WatchScope, WorkReport, read_work_report, wait_for_attention, wait_while_working,
};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallContext, OrquesterTool, READ_ONLY, ScopeClaim, ScopeContext, ScopeReads, ScopeSelf, ThreadCaller, Tier,
    ToolResultKind, ToolSpec, define_tool,
};
use rt::json::{self, Map, Value};
use rt::{Result, date, path};
use serde::Deserialize;
use std::rc::Rc;
use zod::{Schema, z};

/// A work report without another chat's words (§13 a): state and turn numbers stay.
fn report_without_content(report: &WorkReport) -> Map<String, Value> {
    let mut rest = object_of(report);
    for words in ["reply", "replyTruncated", "emptyReply", "hint", "error"] {
        json::delete(&mut rest, words);
    }
    omit_content(&mut rest);
    rest
}

/// `contentOmitted: true, hint: CONTENT_OMITTED_HINT`.
fn omit_content(result: &mut Map<String, Value>) {
    set(result, "contentOmitted", true);
    set(result, "hint", CONTENT_OMITTED_HINT);
}

/// An attention row without the words it may carry (a goal's objective, §13 a).
fn view_without_content(view: &SessionView) -> Map<String, Value> {
    let mut row = object_of(view);
    if let Some(goal) = row.get_mut("chat").and_then(|chat| chat.get_mut("goal")?.as_object_mut()) {
        json::delete(goal, "objective");
    }
    set(&mut row, "contentOmitted", true);
    row
}

// --- wait_for_session (spec §4 row 14, §8.1) ---

const MAX_WAIT_SECONDS: i64 = 600;
const MAX_WAIT_SESSIONS: usize = 20;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WaitArgs {
    session_id: Option<String>,
    session_ids: Option<Vec<String>>,
    project: Option<String>,
    after: Option<String>,
    #[serde(with = "rt::serde_ext::int")]
    timeout_seconds: i64,
}

/// The sessions a wait names: `session_ids`, or `session_id` alone.
fn wait_targets(args: &WaitArgs) -> Vec<String> {
    let named = args.session_ids.clone().unwrap_or_else(|| args.session_id.iter().cloned().collect());
    named.into_iter().collect::<IndexSet<_>>().into_iter().collect()
}

/// One of `session_id`, `session_ids`, `project`; `after` an instant: checked before any lookup.
fn check_wait_args(args: &WaitArgs) -> Result<()> {
    let given = [args.session_id.is_some(), args.session_ids.is_some(), args.project.is_some()].into_iter().filter(|given| *given).count();
    if given > 1 {
        return Err(ToolError::new("INVALID_ARGUMENT", "Pass one of sessionId, sessionIds or project.").into());
    }
    if args.after.as_deref().is_some_and(|after| date::parse(after).is_nan()) {
        return Err(ToolError::new("INVALID_ARGUMENT", "`after` must be an ISO-8601 timestamp.").into());
    }
    Ok(())
}

/// `{ notice }` first when the result carries another chat's words.
fn noticed(words: bool) -> Map<String, Value> {
    let mut result = Map::new();
    if words {
        set(&mut result, "notice", UNTRUSTED_NOTICE);
    }
    result
}

/// A chat waiting on chats it names, with no `after`: until one of them is not working (at once if one already is), registered in the
/// wait registry (`WAIT_CYCLE` across projects, §8.6); each row carries its state and final reply, the reply only with content rights
/// (§13 a, §13 d).
async fn settle_wait(caller: &ThreadCaller, ctx: &ScopeContext, targets: &[String], timeout_ms: f64, single: bool) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let mut releases = Vec::new(); // released on drop, however this ends
    for target in targets {
        releases.push(register_wait(&caller.thread_id, target)?);
    }
    let waited = wait_while_working(api, targets, WaitWhileWorkingOptions::new(timeout_ms, ctx.signal.clone(), ctx.now.clone())).await?;
    if waited.cancelled {
        return Err(ToolError::new("CANCELLED", "The wait was cancelled.").into());
    }
    let sessions = list_sessions(api, None).await?;
    let mut words = false;
    let mut rows: Vec<Map<String, Value>> = Vec::new();
    for id in targets {
        let report = waited.reports.get(id).and_then(Option::as_ref);
        let summary = sessions.iter().find(|s| s.id == *id);
        let (Some(report), Some(summary)) = (report, summary) else {
            let mut closed = Map::new();
            set(&mut closed, "sessionId", id);
            set(&mut closed, "state", "closed");
            rows.push(closed);
            continue;
        };
        let readable = has_content_rights(caller, canonical_project(api, &summary.project_path).await.as_ref(), false);
        if readable && (report.reply.is_some() || report.error.is_some()) {
            words = true;
        }
        let mut row = if readable { object_of(report) } else { report_without_content(report) };
        spread(&mut row, chat_thread_ref(&ctx.caller, &sessions, summary, None));
        rows.push(row);
    }
    let mut result = noticed(words);
    if single {
        spread(&mut result, rows.into_iter().next().unwrap_or_default());
    } else {
        set(&mut result, "sessions", rows);
    }
    set(&mut result, "timedOut", waited.timed_out);
    Ok(result)
}

/// Whether a caller may read a session's words, each project classified once.
struct Rights<'a> {
    ctx: &'a ScopeContext,
    by_project: IndexMap<String, bool>,
}

impl Rights<'_> {
    async fn readable(&mut self, s: &SessionSummary) -> bool {
        let Some(caller) = thread_caller(&self.ctx.caller) else { return true };
        if !self.by_project.contains_key(&s.project_path) {
            let project = canonical_project(&*self.ctx.api, &s.project_path).await;
            self.by_project.insert(s.project_path.clone(), has_content_rights(caller, project.as_ref(), false));
        }
        s.id == caller.thread_id || self.by_project.get(&s.project_path) == Some(&true)
    }
}

/// The attention wait (both audiences; the external one's semantics): until a session the scope selects calls for attention after
/// `after`. Chat rows lacking content rights lose their words; a single session's result adds its state and latest reply.
async fn attention_wait(args: &WaitArgs, ctx: &ScopeContext, after: String, timeout_ms: f64) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let caller = thread_caller(&ctx.caller);
    let targets = wait_targets(args);
    let scope = if let Some(session_id) = &args.session_id {
        WatchScope::Session(find_session(api, session_id).await?.id)
    } else if !targets.is_empty() {
        let listed: IndexSet<String> = list_sessions(api, None).await?.into_iter().map(|s| s.id).collect();
        if let Some(missing) = targets.iter().find(|id| !listed.contains(*id)) {
            let id = clip_text(missing, MAX_ECHO_CHARS);
            return Err(ToolError::new("SESSION_NOT_FOUND", format!("No session with id \"{id}\". Use list_sessions.")).into());
        }
        let wanted: IndexSet<String> = targets.into_iter().collect();
        WatchScope::select(move |s| wanted.contains(&s.id))
    } else if let Some(project) = &args.project {
        let path = resolve_project(api, project, caller).await?.path;
        WatchScope::select(move |s| s.project_path == path)
    } else if let Some(caller) = caller {
        // A chat's default: its own project.
        if caller.project_path.is_empty() {
            return Err(ToolError::new("INVALID_ARGUMENT", "This chat belongs to no project: name sessionId, sessionIds or project.").into());
        }
        let own = caller.project_path.clone();
        WatchScope::select(move |s| s.project_path == own || path::resolve(&[&s.project_path]) == own)
    } else {
        WatchScope::all()
    };
    let r = wait_for_attention(api, WaitForAttentionOptions { scope, after, timeout_ms, signal: ctx.signal.clone(), now: ctx.now.clone() }).await?;
    let view = build_view_context(api).await?;
    // Newest attention first, as the Attention Center lists its flagged rows.
    let mut flagged = r.sessions;
    flagged.sort_by(by_attention);
    let mut rights = Rights { ctx, by_project: IndexMap::new() };
    let mut rows: Vec<Map<String, Value>> = Vec::new();
    let mut words = false;
    for s in &flagged {
        let row = session_view(s, &view);
        let ok = rights.readable(s).await;
        if ok && caller.is_some_and(|caller| s.id != caller.thread_id) && row.chat.as_ref().is_some_and(|chat| chat.goal.is_some()) {
            words = true;
        }
        rows.push(if ok { object_of(&row) } else { view_without_content(&row) });
    }
    let mut result = Map::new();
    set(&mut result, "sessions", rows);
    set(&mut result, "cursor", r.cursor);
    set(&mut result, "timedOut", r.timed_out);
    if let Some(session_id) = &args.session_id {
        // The one session's state and latest reply (content, §13 a).
        if let Some(report) = read_work_report(api, session_id, None).await? {
            let ok = match list_sessions(api, None).await?.iter().find(|s| s.id == *session_id) {
                Some(summary) => rights.readable(summary).await,
                None => false,
            };
            if ok && caller.is_some() && report.reply.is_some() {
                words = true;
            }
            set(&mut result, "state", report.state);
            if ok {
                spread(&mut result, pick_words(&report));
            } else {
                omit_content(&mut result);
            }
        }
    }
    let mut framed = noticed(words);
    spread(&mut framed, result);
    Ok(framed)
}

/// A report's turn and words, for a single-session attention result.
fn pick_words(report: &WorkReport) -> Map<String, Value> {
    let mut words = Map::new();
    if let Some(last_turn) = &report.last_turn {
        set(&mut words, "lastTurn", last_turn);
    }
    if let Some(reply) = &report.reply {
        set(&mut words, "reply", reply);
    }
    if report.reply_truncated {
        set(&mut words, "replyTruncated", true);
    }
    if report.empty_reply {
        set(&mut words, "emptyReply", true);
        if let Some(hint) = &report.hint {
            set(&mut words, "hint", hint);
        }
    }
    if let Some(error) = &report.error {
        set(&mut words, "error", error);
    }
    words
}

/// A factory: one instance in two fields is listed as a "$ref" (see `catalog/registry_test.rs`).
fn session_id_field() -> Schema {
    z::string().min(1)
}

async fn scope_wait_for_session(args: WaitArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    check_wait_args(&args)?;
    let targets = wait_targets(&args);
    let metadata = || ScopeClaim { reads: ScopeReads::Metadata, ..Default::default() };
    let base = ScopeClaim { sessions: targets.clone(), ..metadata() };
    let Some(caller) = thread_caller(&ctx.caller) else { return Ok(base) };
    let mut projects: Vec<String> = Vec::new();
    for target in targets.iter().filter(|target| **target != caller.thread_id) {
        for project in session_claim(&ctx, target, metadata()).await?.projects {
            if !projects.contains(&project) {
                projects.push(project);
            }
        }
    }
    if let Some(project) = &args.project {
        let resolved = resolve_project(&*ctx.api, project, Some(caller)).await?;
        let Some(project) = canonical_project(&*ctx.api, &resolved.path).await else {
            let project = clip_text(project, MAX_ECHO_CHARS);
            return Err(ToolError::new("PROJECT_NOT_FOUND", format!("No project at \"{project}\". Use list_projects.")).into());
        };
        projects.push(project.canonical);
    }
    Ok(ScopeClaim { projects, self_: Some(ScopeSelf::Refuse), ..base })
}

async fn approve_wait_for_session(args: WaitArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let targets = wait_targets(&args);
    let timeout = row("Timeout", format!("{} s", args.timeout_seconds));
    if let [target] = &targets[..] {
        return session_card(&ctx, target, "wait on", vec![timeout], SessionCardMore::default()).await;
    }
    let label = if args.project.is_some() { "Project" } else { "Sessions" };
    let place = args.project.unwrap_or_else(|| targets.join(", "));
    Ok(ApprovalPreview {
        title: format!("{} wants to wait on chats in another project", agent_label(&ctx.caller)),
        scope_label: "Another project".to_owned(),
        sections: vec![ApprovalPreviewSection::Fields {
            title: Some("Request".to_owned()),
            rows: vec![row("Action", "wait on the status of"), row(label, place), timeout],
        }],
        ..Default::default()
    })
}

async fn run_wait_for_session(args: WaitArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    check_wait_args(&args)?;
    let after = args.after.clone().unwrap_or_else(|| date::iso(ctx.now()));
    let timeout_ms = (args.timeout_seconds * 1000) as f64;
    let targets = wait_targets(&args);
    if let Some(caller) = thread_caller(&ctx.caller).filter(|_| !targets.is_empty() && args.after.is_none()) {
        return settle_wait(caller, &ctx, &targets, timeout_ms, args.session_ids.is_none()).await;
    }
    attention_wait(&args, &ctx, after, timeout_ms).await
}

fn build_wait_for_session() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "wait_for_session".into(),
        title: "Wait for a session".into(),
        description: "Block until a session (sessionId, any of sessionIds, a project's, or any) needs attention (question, approval, plan, finished turn, error) after `after` (default now); pass the result's `cursor` back as `after`. Never poll. A one-session result adds its `state` and latest `reply`.".into(),
        input: z::shape([
            ("sessionId", session_id_field().optional()),
            ("sessionIds", z::array(session_id_field()).min(1).max(MAX_WAIT_SESSIONS).optional()),
            ("project", z::string().optional().describe("Path or \"workspace/project\".")),
            ("after", z::string().optional().describe("ISO time: the last result's cursor.")),
            ("timeoutSeconds", z::number().int().min(1).max(MAX_WAIT_SECONDS).default(120)),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Read.into(),
        annotations: READ_ONLY,
        result_kind: ToolResultKind::Json,
    };
    define_tool(
        OrquesterTool::new(spec, scope_wait_for_session, run_wait_for_session)
            .with_chat_note("Without `after`, sessionId(s) return once one is not working (at once if one already is), with its final reply. Default: this chat's project.")
            .with_approval(approve_wait_for_session),
    )
}

thread_local! {
    static WAIT_FOR_SESSION: AnyOrquesterTool = build_wait_for_session();
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([wait_for_session_tool()]);
}

/// `wait_for_session`: every call returns the same tool, the one in [`watch_family`].
pub fn wait_for_session_tool() -> AnyOrquesterTool {
    WAIT_FOR_SESSION.with(Rc::clone)
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn watch_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
