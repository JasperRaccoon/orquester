//! Port of apps/daemon/src/mcp/tools/lineage.ts
//!
//! Catalog family module `lineage` (`fork_session`, `merge_back_session`; unified MCP design 2026-10-15 §4 rows 15 and 16) for both
//! audiences. `merge_back_session` sends a FORK's result to its parent, and delivers or discards a queued delivery for its receiver or
//! sender. A chat's fork is marked `agent_created` (the fork route honours it only from the forked chat's own agent, §13 c) and inherits
//! workflow ownership through the service (§5.4). Merge-back is for forks only: a delegated or opened chat's final reply goes back by
//! itself (§8.5). `get_session_lineage` and `resolve_merge_back` are folded into `get_session` and `merge_back_session` (§11).
//!
//! Every call goes through the daemon's own routes (`agent_chat_routes` fork, merge_back, merge_back_item), so the GUI's checks and the
//! host's refusals apply unchanged.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentAdapterId, ApprovalPreviewFieldRow, SessionStatus, SessionSummary, ToolsetId};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ForkSessionRequest, InteractionMode, MergeBackAction, MergeBackActionRequest, MergeBackRequest, ModelSelection, ProviderOptionSelectionValue,
    SETTLED_TURN_STATES, ThreadForkRole, ThreadHeadQuery, ThreadLineage, ThreadLineageRelation, ThreadToolRelation, agent_chat_routes, started_turns,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonChatBoxTarget, DaemonMethod, DaemonRequestOptions};
use orq_mcp_1::mcp::errors::{ToolError, expect_ok};
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text, to_safe_tool_error};
use orq_mcp_2::mcp::addressing::canonical_project;
use orq_mcp_3::mcp::agents::{LoadAgentsOptions, ModelSelectionInput, find_agent, find_model, load_agents, resolve_model_selection, validate_account_id};
use orq_mcp_4::mcp::profiles::{profile_names, profile_ref, resolve_profile_arg};
use orq_mcp_4::mcp::reads::{SendCommandOptions, list_sessions, post_idempotent, read_session, read_thread, read_thread_head, require_chat_session};
use orq_mcp_4::mcp::views::chat_detail;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalPreview, Audience, CallContext, MUTATING, OrquesterTool, PerCall, ScopeClaim, ScopeContext, ScopeReads, ScopeSelf, Tier,
    ToolResultKind, ToolSpec, define_tool,
};
use orq_mcp_tools_1::mcp::tools::boxes::{ACCOUNT_SPEND, BOX_ACCOUNT_PIN, BoxAccountExposure, box_account_card, exposed_box, require_box_account_card};
use orq_mcp_tools_3::mcp::tools::session_access::{SessionCardMore, chat_thread_ref, session_card, session_claim, thread_caller};
use orq_mcp_tools_3::mcp::tools::sessions::{MAX_RUNNING_SESSIONS_PER_PROJECT, OPTIONS_SCHEMA};
use orq_mcp_tools_5::mcp::tools::messages::launch_model;
use rt::Result;
use rt::json::{self, Map, Value};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::rc::Rc;
use zod::{Schema, z};

fn tool_error(code: &str, message: impl Into<String>) -> rt::Error {
    ToolError::new(code, message).into()
}

fn invalid(message: impl Into<String>) -> rt::Error {
    tool_error("INVALID_ARGUMENT", message)
}

/// `object[key] = value`.
fn set(object: &mut Map<String, Value>, key: &str, value: impl Serialize) {
    object.insert(key.to_owned(), json::to_value(&value));
}

/// `{ ...answer }`: a route's answer as the tool's result. An answer that is no object spreads to nothing, never to a failure: what was
/// asked is done by then.
fn spread(answer: &Value) -> Map<String, Value> {
    let mut result = Map::new();
    json::spread(&mut result, answer);
    result
}

// --- fork_session ---

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ForkArgs {
    session_id: Option<String>,
    #[serde(default, with = "rt::serde_ext::int_opt")]
    through_turn: Option<i64>,
    message_id: Option<String>,
    title: Option<String>,
    /// `Some(None)`: Global.
    #[serde(default, with = "rt::serde_ext::double_option")]
    profile: Option<Option<String>>,
    agent: Option<String>,
    model: Option<String>,
    options: Option<IndexMap<String, ProviderOptionSelectionValue>>,
    account_id: Option<String>,
}

const WITH_LEGACY: LoadAgentsOptions = LoadAgentsOptions { include_legacy_models: true };

fn box_target(summary: &SessionSummary) -> DaemonChatBoxTarget {
    DaemonChatBoxTarget { project_path: summary.project_path.clone(), thread_id: None }
}

/// The fork body's cut by turn number (the transcript's numbers), its turn and role: `finished_only` while the caller forks its own
/// running conversation.
async fn fork_cut(api: &dyn DaemonApi, session_id: &str, through_turn: i64, finished_only: bool) -> Result<(String, ThreadForkRole)> {
    let thread = read_thread(api, session_id).await?;
    let started = started_turns(&thread.turns);
    let count = started.len();
    if count == 0 {
        return Err(invalid("This conversation has no turn to fork from yet."));
    }
    let wanted = usize::try_from(through_turn).unwrap_or(0);
    if finished_only {
        // Only finished turns fork: yours is still running, so the latest finished one is the most a fork keeps.
        let finished = started.iter().rposition(|turn| SETTLED_TURN_STATES.contains(&turn.state)).map_or(0, |index| index + 1);
        if wanted > finished {
            return Err(invalid(if wanted <= count {
                format!("Turn {through_turn} has not finished; the latest finished turn is {finished}. Fork through that, or leave throughTurn out.")
            } else {
                format!("throughTurn must be between 0 and {finished}, the latest finished turn.")
            }));
        }
    } else if wanted > count {
        let plural = if count == 1 { "" } else { "s" };
        return Err(invalid(format!("throughTurn must be between 0 and {count}: this conversation has {count} started turn{plural}.")));
    }
    // Through turn N is turn N itself; before the first is turn 1's user side.
    Ok(match wanted.checked_sub(1) {
        None => (started[0].turn_id.to_owned(), ThreadForkRole::User),
        Some(index) => (started[index].turn_id.to_owned(), ThreadForkRole::Assistant),
    })
}

/// Refuse a fork once the target's project holds as many open chats as a tool may add to (§5.6). Projects compare canonically (two
/// spellings of one project are one project).
async fn assert_room_in_project(api: &dyn DaemonApi, sessions: &[SessionSummary], project_path: &str) -> Result<()> {
    let own = canonical_project(api, project_path).await.map(|project| project.canonical);
    let mut roots: HashMap<&str, Option<String>> = HashMap::new();
    let mut running = 0;
    for s in sessions.iter().filter(|s| s.status == SessionStatus::Running) {
        if !roots.contains_key(s.project_path.as_str()) {
            roots.insert(&s.project_path, canonical_project(api, &s.project_path).await.map(|project| project.canonical));
        }
        if s.project_path == project_path || (own.is_some() && roots.get(s.project_path.as_str()) == Some(&own)) {
            running += 1;
        }
    }
    if running >= MAX_RUNNING_SESSIONS_PER_PROJECT {
        let message = format!("{running} sessions are open in this project (limit {MAX_RUNNING_SESSIONS_PER_PROJECT}); the user has to close some first.");
        return Err(tool_error("SESSION_BUSY", message));
    }
    Ok(())
}

/// The daemon's refusals of a launch's Agent Profile.
const PROFILE_REFUSALS: &[&str] = &["PROFILE_NOT_FOUND", "PROFILE_NOT_READY", "PROFILE_UNSUPPORTED_AGENT"];

/// The profile a fork asks for or inherits.
enum ForkProfile {
    Global,
    Named(String),
    /// Inherited: only its id is known.
    Id(String),
}

/// What the fork route answered: read loosely, as TS does (the fork exists whatever its answer looks like).
struct Forked {
    session: SessionSummary,
    /// `strategy`, `lineage` and `handoff`.
    rest: Map<String, Value>,
}

/// The fork route, its profile refusal naming the profile.
async fn fork_with_profile(api: &dyn DaemonApi, target: &str, body: &ForkSessionRequest, profile: &ForkProfile) -> Result<Forked> {
    // A fresh commandId, re-sent unchanged on a 503: a retry lands on the same fork, never a second one.
    let error = match post_idempotent::<Map<String, Value>>(api, &agent_chat_routes::fork(target), body, SendCommandOptions::default()).await {
        Ok(mut rest) => {
            let session = read_session(json::delete(&mut rest, "session").unwrap_or_default())?;
            return Ok(Forked { session, rest });
        }
        Err(error) => error,
    };
    let Some(refused) = error.downcast_ref::<ToolError>().filter(|refused| PROFILE_REFUSALS.contains(&refused.code.as_str())).cloned() else {
        return Err(error);
    };
    let named = match profile {
        ForkProfile::Global => return Err(error),
        ForkProfile::Named(name) => name.clone(),
        ForkProfile::Id(id) => profile_names(api).await.get(id).unwrap_or(id).clone(),
    };
    let message =
        format!("Agent Profile \"{named}\" could not be used, so nothing was forked: {} Fork with another `profile`, or \"global\".", refused.message);
    Err(ToolError { message, ..refused }.into())
}

/// What [`fork_target`] resolved; the default names nothing.
#[derive(Default)]
struct ForkAt {
    ref_id: Option<String>,
    account_id: Option<String>,
    model_selection: Option<ModelSelection>,
    is_legacy: bool,
}

/// The fork's agent, model, options and account (`agent`, `model`, `options`, `accountId`), checked as create_session checks them.
/// Another agent needs a model from ITS catalogue (named, else its launch default); the same agent keeps its own unless one is named.
async fn fork_target(api: &dyn DaemonApi, summary: &SessionSummary, args: &ForkArgs) -> Result<ForkAt> {
    let same_agent = args.agent.as_ref().is_none_or(|agent| *agent == summary.ref_id);
    if same_agent && args.model.is_none() && args.options.is_none() && args.account_id.is_none() {
        return Ok(ForkAt::default());
    }
    let ref_id = args.agent.as_ref().unwrap_or(&summary.ref_id);
    let agents = load_agents(api, WITH_LEGACY).await?;
    let agent = find_agent(&agents, ref_id)?;
    if !agent.enabled {
        return Err(invalid(format!("{ref_id} is not available on this host (not installed or disabled).")));
    }
    if args.account_id.as_ref().is_some_and(|id| id != "system") && agent.adapter == AgentAdapterId::Opencode {
        return Err(invalid("OpenCode chats run under the server's own identity: leave accountId out."));
    }
    let account_id = validate_account_id(agent, args.account_id.as_deref())?;
    let mut at = ForkAt { ref_id: (!same_agent).then(|| ref_id.clone()), account_id, ..Default::default() };
    if !same_agent {
        let model = launch_model(agent, args.model.as_deref(), None)?;
        at.is_legacy = model.is_legacy;
        let selection = resolve_model_selection(agent, ModelSelectionInput { model: Some(&model.slug), options: args.options.as_ref(), current: None })?;
        at.model_selection = Some(ModelSelection { instance_id: None, model: selection.model, options: Some(selection.options), origin: rt::Origin::new() });
    } else if args.model.is_some() || args.options.is_some() {
        let current = read_thread_head(api, &summary.id, &ThreadHeadQuery::default()).await?.head.model_selection;
        if let Some(model) = &args.model {
            at.is_legacy = find_model(agent, model)?.is_legacy == Some(true);
        }
        let input = ModelSelectionInput { model: args.model.as_deref(), options: args.options.as_ref(), current: Some(&current) };
        let selection = resolve_model_selection(agent, input)?;
        at.model_selection = Some(ModelSelection { instance_id: current.instance_id, model: selection.model, options: Some(selection.options), origin: rt::Origin::new() });
    }
    Ok(at)
}

/// What a chat's fork would newly give a box ([`exposed_box`]): the account it names, else (another agent) that agent's default, else
/// the original's own.
async fn fork_box_account(args: &ForkArgs, api: &dyn DaemonApi, summary: &SessionSummary) -> Result<Option<BoxAccountExposure>> {
    let target = box_target(summary);
    if api.optional().boxes_of_chat.is_none_or(|boxes_of_chat| boxes_of_chat(&target).is_empty()) {
        return Ok(None);
    }
    let ref_id = args.agent.as_ref().unwrap_or(&summary.ref_id);
    let agents = load_agents(api, WITH_LEGACY).await?;
    let agent = find_agent(&agents, ref_id)?;
    let own = if *ref_id == summary.ref_id { summary.account_id.clone() } else { Some(agent.default_account_id.clone()) };
    let Some(account_id) = validate_account_id(agent, args.account_id.as_deref())?.or(own) else { return Ok(None) };
    let Some(r#box) = exposed_box(api, &target, Some(&account_id)) else { return Ok(None) };
    let label = agent.accounts.iter().find(|account| account.id == account_id).map_or_else(|| account_id.clone(), |account| account.label.clone());
    Ok(Some(BoxAccountExposure { r#box, account_id, label, agent: agent.id.clone() }))
}

async fn scope_fork_session(args: ForkArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    if args.through_turn.is_some() && args.message_id.is_some() {
        return Err(invalid("Give throughTurn or messageId, not both."));
    }
    let caller = thread_caller(&ctx.caller);
    let Some(target) = args.session_id.as_deref().or(caller.map(|caller| caller.thread_id.as_str())) else {
        return Err(invalid("sessionId is required: the session to fork."));
    };
    // The fork carries the original's conversation into a tab the caller can read: a content read.
    let claim = ScopeClaim { reads: ScopeReads::Content, self_: Some(ScopeSelf::Allow), ..Default::default() };
    let claim = session_claim(&ctx, target, claim).await?;
    if caller.is_none() || ctx.api.optional().boxes_of_chat.is_none() {
        return Ok(claim);
    }
    let summary = require_chat_session(&*ctx.api, target).await?;
    let resolved = fork_box_account(&args, &*ctx.api, &summary).await?.map(|_| ACCOUNT_SPEND);
    Ok(ScopeClaim { resolved, ..claim })
}

/// A card's `fields` row.
fn row(label: &str, value: impl Into<String>) -> ApprovalPreviewFieldRow {
    ApprovalPreviewFieldRow { label: label.to_owned(), value: value.into(), state: None }
}

async fn approve_fork_session(args: ForkArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    let caller = thread_caller(&ctx.caller);
    let target = args.session_id.as_deref().or(caller.map(|caller| caller.thread_id.as_str())).unwrap_or_default();
    let options = args.options.as_ref().map(json::stringify);
    let rows = [
        ("Through turn", args.through_turn.map(|turn| turn.to_string())),
        ("At message", args.message_id.clone()),
        ("Fork title", args.title.clone()),
        ("Agent Profile", args.profile.clone().map(|profile| profile.unwrap_or_else(|| "Global".to_owned()))),
        ("Continue in agent", args.agent.clone()),
        ("Model", args.model.clone()),
        ("Options", options),
        ("Account", args.account_id.clone()),
    ];
    let rows = rows.into_iter().filter_map(|(label, value)| Some(row(label, value?))).collect();
    let base = session_card(&ctx, target, "fork", rows, SessionCardMore::default()).await?;
    let Some(caller) = caller.filter(|_| ctx.api.optional().boxes_of_chat.is_some()) else { return Ok(base) };
    let summary = require_chat_session(&*ctx.api, target).await?;
    Ok(match fork_box_account(&args, &*ctx.api, &summary).await? {
        Some(exposure) => box_account_card(base, &exposure, caller),
        None => base,
    })
}

/// The session a call without `sessionId` means: the calling chat's own (an external caller always names one: `scope` checked).
fn target_of(session_id: Option<&String>, ctx: &ScopeContext) -> Result<String> {
    let own = thread_caller(&ctx.caller).map(|caller| &caller.thread_id);
    session_id.or(own).cloned().ok_or_else(|| invalid("sessionId is required."))
}

async fn run_fork_session(args: ForkArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let caller = thread_caller(&ctx.caller);
    let target = target_of(args.session_id.as_ref(), &ctx)?;
    let own = caller.is_some_and(|caller| caller.thread_id == target);
    let summary = require_chat_session(api, &target).await?;
    let sessions = list_sessions(api, None).await?;
    assert_room_in_project(api, &sessions, &summary.project_path).await?;
    // The fork's profile (spec 2026-10-18 §5.5): named (null = Global), else the original's. A tool's fork is unattended.
    let (profile_id, profile) = match &args.profile {
        None => (None, summary.profile_id.clone().flatten().map_or(ForkProfile::Global, ForkProfile::Id)),
        Some(None) => (Some(None), ForkProfile::Global),
        Some(Some(named)) => match resolve_profile_arg(api, named).await? {
            None => (Some(None), ForkProfile::Global),
            Some(found) => (Some(Some(found.id)), ForkProfile::Named(found.name)),
        },
    };
    let mut body = ForkSessionRequest { unattended: Some(true), profile_id, title: args.title.clone(), ..Default::default() };
    body.target.message_id = args.message_id.clone();
    if let Some(through_turn) = args.through_turn {
        let (turn_id, role) = fork_cut(api, &target, through_turn, own).await?;
        body.target.turn_id = Some(turn_id);
        body.target.role = Some(role);
    }
    // Another agent, model or account: checked as create_session checks them, before anything is made.
    let ForkAt { ref_id, account_id, model_selection, is_legacy } = fork_target(api, &summary, &args).await?;
    let model = model_selection.as_ref().map(|selection| selection.model.clone());
    (body.ref_id, body.account_id, body.model_selection) = (ref_id, account_id, model_selection);
    if caller.is_some() {
        // What the card approved is what runs; an account new to the box runs only with a card.
        if let Some(pinned) = ctx.approval.as_ref().and_then(|approval| approval.pins.as_ref()?.get(BOX_ACCOUNT_PIN)) {
            body.account_id = Some(pinned.clone());
        } else if api.optional().boxes_of_chat.is_some() {
            let ref_id = args.agent.as_ref().unwrap_or(&summary.ref_id);
            let account_id = match &body.account_id {
                Some(account_id) => Some(account_id.clone()),
                None if *ref_id == summary.ref_id => summary.account_id.clone(),
                None => Some(find_agent(&load_agents(api, WITH_LEGACY).await?, ref_id)?.default_account_id.clone()),
            };
            require_box_account_card(&ctx, &box_target(&summary), account_id.as_deref(), "fork_session")?;
        }
    }
    // A chat's fork is its own child (§13 c): the route keeps the flag only from the forked chat's own agent.
    body.agent_created = caller.is_some();
    let Forked { session, rest } = fork_with_profile(api, &target, &body, &profile).await?;
    let lineage = rest.get("lineage");
    let mut result = Map::new();
    if caller.is_some() {
        set(&mut result, "sessionId", &session.id);
        set(&mut result, "title", &session.title);
    }
    if let Some(strategy) = rest.get("strategy") {
        set(&mut result, "strategy", strategy);
    }
    // A continuation says where it runs and what its transcript carries.
    if lineage.is_some_and(|lineage| lineage.get("sourceAgent").is_some()) {
        set(&mut result, "agent", &session.ref_id);
        set(&mut result, "accountId", json::non_empty(session.account_id.as_deref()).unwrap_or("system"));
    }
    if let Some(model) = model {
        set(&mut result, "model", model);
    }
    if is_legacy {
        set(&mut result, "isLegacy", true);
    }
    if let Some(handoff) = rest.get("handoff") {
        set(&mut result, "handoff", handoff);
    }
    if caller.is_some() {
        let profile_id = session.profile_id.as_ref().and_then(Option::as_deref);
        set(&mut result, "profile", profile_ref(profile_id, &profile_names(api).await));
        if let Some(forked_from) = lineage.and_then(|lineage| lineage.get("forkedFrom")).filter(|point| json::truthy(point)) {
            set(&mut result, "forkedFrom", forked_from);
        }
        let relation = if own { ThreadToolRelation::Fork } else { ThreadToolRelation::Thread };
        result.extend(chat_thread_ref(&ctx.caller, &sessions, &session, Some(relation)));
        return Ok(result);
    }
    if let Some(lineage) = lineage {
        set(&mut result, "lineage", lineage);
    }
    match chat_detail(api, &session.id).await {
        Ok(detail) => set(&mut result, "session", detail),
        Err(error) => {
            // The fork exists now: a caller told only that the read failed would fork again.
            let failure = to_safe_tool_error(&error).structured_content;
            let mut detail = Map::new();
            set(&mut detail, "sessionId", &session.id);
            set(&mut detail, "created", true);
            let message = format!("Session {} was forked but could not be read: {}", session.id, failure.message);
            return Err(ToolError::with_detail(failure.code, message, detail).into());
        }
    }
    Ok(result)
}

fn catalog_session_id() -> Schema {
    z::string().min(1).optional()
}

fn build_fork_session() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "fork_session".to_owned(),
        title: "Fork a chat session".to_owned(),
        description: "Fork a chat into a new idle tab (same project, agent, settings, Agent Profile) holding its conversation through `throughTurn` (transcript numbers; default: the latest finished turn) or up to `messageId`. A bad profile fails it. send_message the fork work; it returns its result with merge_back_session. `agent` or `accountId` CONTINUES it in another agent or account: a fresh session handed the first request and newest messages its model's window fits (≤64 KB; `handoff` counts), the rest via read_transcript. `model`/`options` as create_session.".to_owned(),
        input: z::shape([
            ("sessionId", catalog_session_id()),
            ("throughTurn", z::number().int().min(0).optional().describe("Keep turns 1..N (0: none).")),
            ("messageId", z::string().min(1).max(200).optional().describe("Fork at this message (a user message: just before it).")),
            ("title", z::string().trim().min(1).max(200).optional()),
            ("profile", z::string().trim().min(1).max(200).nullable().optional().describe("Agent Profile id/name; null: Global.")),
            ("agent", z::string().min(1).max(64).optional().describe("Another agent to continue in (list_agents).")),
            ("model", z::string().min(1).max(200).optional().describe("For the fork's agent (list_agents).")),
            ("options", OPTIONS_SCHEMA.optional()),
            ("accountId", z::string().min(1).max(200).optional().describe("Another account (list_agents) or \"system\".")),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Act.into(),
        annotations: MUTATING,
        result_kind: ToolResultKind::Json,
    };
    define_tool(
        OrquesterTool::new(spec, scope_fork_session, run_fork_session)
            .with_chat_note("Default: this chat (your running turn is not included).")
            // Only a chat's fork that gives a box a new account spends (looked up by `scope`).
            .with_spend_family(PerCall::by(|_: &ForkArgs, scope| scope.resolved?.spend_family))
            .with_approval(approve_fork_session),
    )
}

// --- merge_back_session ---

/// Why a session that is no fork cannot merge back (§8.5): a delegate's final reply is its result and an opened chat's goes back by
/// itself; `is_self` words it for the chat itself, else for an outsider.
fn not_a_fork(lineage: Option<&ThreadLineage>, is_self: bool) -> Option<&'static str> {
    let Some(lineage) = lineage else { return Some("This session was not forked from another one: there is nothing to merge back into.") };
    match (lineage.relation, is_self) {
        (ThreadLineageRelation::Fork, _) => None,
        (ThreadLineageRelation::Delegate, true) => Some(
            "This is a delegated task: your final reply is delivered to your parent automatically as its result. End your turn with it instead of merging back.",
        ),
        (ThreadLineageRelation::Delegate, false) => {
            Some("That session is a delegated task: its final reply is delivered to its parent automatically as its result. Merge-back is for forks.")
        }
        (ThreadLineageRelation::Opened, true) => Some(
            "This chat was opened by another chat, not forked from it: your final reply goes back to it by itself when it asked for one; otherwise answer it with send_message.",
        ),
        (ThreadLineageRelation::Opened, false) => Some("That session was opened by another chat, not forked from it. Merge-back is for forks."),
    }
}

/// The lineage of a fork; the refusal of anything else.
fn fork_lineage(lineage: Option<&ThreadLineage>, is_self: bool) -> Result<&ThreadLineage> {
    match (not_a_fork(lineage, is_self), lineage) {
        (None, Some(lineage)) => Ok(lineage),
        (refusal, _) => Err(invalid(refusal.unwrap_or_default())),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergeArgs {
    session_id: Option<String>,
    text: Option<String>,
    merge_id: Option<String>,
    action: Option<MergeBackAction>,
}

async fn scope_merge_back_session(args: MergeArgs, ctx: ScopeContext) -> Result<ScopeClaim> {
    let acting = args.merge_id.is_some() || args.action.is_some();
    if acting && (args.merge_id.is_none() || args.action.is_none()) {
        return Err(invalid("mergeId and action go together."));
    }
    if acting && args.text.is_some() {
        return Err(invalid("text sends a merge; mergeId and action act on a queued one. Not both."));
    }
    let discards = args.action == Some(MergeBackAction::Discard);
    let Some(caller) = thread_caller(&ctx.caller) else {
        let Some(session_id) = args.session_id else { return Err(invalid("sessionId is required.")) };
        return Ok(ScopeClaim { sessions: vec![session_id], writes: discards, ..Default::default() });
    };
    if args.session_id.is_some_and(|id| id != caller.thread_id) {
        return Err(tool_error("PERMISSION_DENIED", "A chat merges back, delivers or discards only as itself: leave sessionId out."));
    }
    let own = ScopeClaim { sessions: vec![caller.thread_id.clone()], writes: discards, ..Default::default() };
    if acting {
        return Ok(own);
    }
    if args.text.is_none() {
        return Err(invalid("text is required: write your whole result into it (your reply in this turn is not finished yet)."));
    }
    let sessions = list_sessions(&*ctx.api, None).await?;
    let lineage = fork_lineage(sessions.iter().find(|s| s.id == caller.thread_id).and_then(|s| s.lineage.as_ref()), true)?;
    // The parent's turn is caused by this merge: the turn policy and the exchange apply to it (§5.3, §8.4). A parent that is closed is
    // left to the route, which refuses it.
    let Some(parent) = sessions.iter().find(|s| s.id == lineage.parent_thread_id) else { return Ok(own) };
    let claim = session_claim(&ctx, &parent.id, ScopeClaim { causes_turn_in: vec![parent.id.clone()], ..Default::default() }).await?;
    Ok(ScopeClaim { sessions: vec![caller.thread_id.clone(), parent.id.clone()], ..claim })
}

async fn approve_merge_back_session(args: MergeArgs, ctx: ScopeContext) -> Result<ApprovalPreview> {
    // Only a send reaches another chat: its parent (a fork lives in its parent's project, so this card is rare).
    let parent = match thread_caller(&ctx.caller) {
        Some(caller) => {
            let own = list_sessions(&*ctx.api, None).await?.into_iter().find(|s| s.id == caller.thread_id);
            own.and_then(|s| s.lineage).map(|lineage| lineage.parent_thread_id)
        }
        None => None,
    };
    let session_id = parent.or(args.session_id).unwrap_or_default();
    session_card(&ctx, &session_id, "merge a fork's result into", vec![], SessionCardMore { text: args.text, ..Default::default() }).await
}

async fn run_merge_back_session(args: MergeArgs, ctx: CallContext) -> Result<Map<String, Value>> {
    let api = &*ctx.api;
    let caller = thread_caller(&ctx.caller);
    let target = target_of(args.session_id.as_ref(), &ctx)?;
    if let (Some(merge_id), Some(action)) = (&args.merge_id, args.action) {
        let opts = DaemonRequestOptions { body: Some(json::to_value(&MergeBackActionRequest { action })), ..Default::default() };
        let done: Value = expect_ok(api.request(DaemonMethod::Post, &agent_chat_routes::merge_back_item(&target, merge_id), opts).await?)?;
        return Ok(spread(&done));
    }
    let summary = require_chat_session(api, &target).await?;
    let lineage = fork_lineage(summary.lineage.as_ref(), caller.is_some())?;
    let mut interaction_mode = None;
    if caller.is_some() && ctx.turn.interaction_mode == InteractionMode::Plan {
        // Plan carries on (§5.3): the parent's turn plans too; refused for an agent with no plan mode.
        if let Some(parent) = list_sessions(api, None).await?.into_iter().find(|s| s.id == lineage.parent_thread_id)
            && !find_agent(&load_agents(api, LoadAgentsOptions::default()).await?, &parent.ref_id)?.supports.plan_mode
        {
            let agent = clip_text(&parent.ref_id, MAX_ECHO_CHARS);
            let message = format!("You are planning and {agent} has no plan mode, so your result cannot be merged into it now. Propose it in your plan instead.");
            return Err(tool_error("PERMISSION_DENIED", message));
        }
        interaction_mode = Some(InteractionMode::Plan);
    }
    // A fresh commandId (the merge's id), re-sent unchanged on a 503: a retry is the same merge.
    let body = MergeBackRequest { text: args.text, interaction_mode, caused_by: ctx.turn.caused_by.clone(), ..Default::default() };
    let answer: Value = post_idempotent(api, &agent_chat_routes::merge_back(&target), body, SendCommandOptions::default()).await?;
    let mut result = spread(&answer);
    if caller.is_some() {
        let sessions = list_sessions(api, None).await?;
        let parent = result.get("parentSessionId").and_then(Value::as_str).and_then(|id| sessions.iter().find(|s| s.id == id));
        if let Some(parent) = parent {
            result.extend(chat_thread_ref(&ctx.caller, &sessions, parent, Some(ThreadToolRelation::Parent)));
        }
    }
    Ok(result)
}

fn build_merge_back_session() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: "merge_back_session".to_owned(),
        title: "Merge a fork back".to_owned(),
        description: "Send a fork's result to the chat it was forked from, marked as the fork's: `text` (called from outside the fork, default: its final reply); queued (`delivery: \"queued\"`) unless that chat is idle. Forks only: delegated and opened chats report back by themselves. `mergeId` + `action`: deliver now or discard a queued delivery (get_session pendingDeliveries), as receiver or sender.".to_owned(),
        input: z::shape([
            ("sessionId", catalog_session_id()),
            ("text", z::string().trim().min(1).max(100_000).optional()),
            ("mergeId", z::string().min(1).max(200).optional()),
            ("action", z::enum_(MergeBackAction::ALL.iter().map(|action| action.as_str())).optional()),
        ]),
        audiences: vec![Audience::External, Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Act.into(),
        annotations: MUTATING,
        result_kind: ToolResultKind::Json,
    };
    define_tool(
        OrquesterTool::new(spec, scope_merge_back_session, run_merge_back_session)
            .with_chat_note("Default: this chat, the fork; put your whole result in `text`.")
            .with_approval(approve_merge_back_session),
    )
}

thread_local! {
    static FORK_SESSION: AnyOrquesterTool = build_fork_session();
    static MERGE_BACK_SESSION: AnyOrquesterTool = build_merge_back_session();
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([fork_session_tool(), merge_back_session_tool()]);
}

/// `fork_session`: every call returns the same tool, the one in [`lineage_family`].
pub fn fork_session_tool() -> AnyOrquesterTool {
    FORK_SESSION.with(Rc::clone)
}

/// `merge_back_session`: every call returns the same tool, the one in [`lineage_family`].
pub fn merge_back_session_tool() -> AnyOrquesterTool {
    MERGE_BACK_SESSION.with(Rc::clone)
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn lineage_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}

#[cfg(test)]
#[path = "lineage_test.rs"]
mod lineage_test;
