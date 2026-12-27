//! Port of apps/daemon/src/mcp/executor.ts
//!
//! THE executor (unified MCP design 2026-10-15 §3.3): the only caller of a catalog tool's `run`, for both transports: the external
//! `/mcp` server (`server.rs`) and the in-chat session-tool route (`session_tools/route.rs`).
//!
//! ```text
//! look up (audience)                     → TOOL_NOT_FOUND
//! parse (strict, audience schema)        → INVALID_ARGUMENT (stripped keys refused too)
//! scope = tool.scope(args)               → THREAD_NOT_FOUND | PROJECT_NOT_FOUND | PERMISSION_DENIED
//! gate (chat only; external = allow)     → deny: PERMISSION_DENIED | ADMIN_NOT_AVAILABLE
//!   card → grant? else preview (> 1 MiB → PREVIEW_TOO_LARGE), arguments frozen, port.request
//!          → APPROVAL_DENIED | APPROVAL_TIMEOUT | cancelled; the gate re-runs on the caller as it is now
//!          (a `spend` card — boxes — never looks for or offers a grant)
//! turn policy + exchange (scope.causes_turn_in) → PERMISSION_DENIED | EXCHANGE_LIMIT
//! run(frozen args, ctx) → ok() / the tool's CallToolResult / to_safe_tool_error()
//! ```
//!
//! Every daemon request a tool makes carries the caller's principal (`DaemonRequestOptions::principal`, a fresh single-use nonce each):
//! `agent` for a chat caller, `external {credentialId}` for an external client (`principal.rs`).
use indexmap::{IndexMap, IndexSet};
use mcp_sdk::types::{CallToolResult, ContentBlock};
use orq_api_5::api_pkg::{
    AdminFamily, ApprovalFamily, ApprovalKind, ApprovalPreviewSection, GRANT_TABLE, GrantOptionsInput, TOOL_APPROVAL_DENY_REASON_MAX_CHARS,
    TOOL_APPROVAL_FULL_PREVIEW_MAX_BYTES, TOOL_APPROVAL_REASON_MAX_CHARS, TOOL_APPROVAL_REFERENCE_KEY, ToolApprovalGrantScope,
    ToolApprovalReference, ToolApprovalReferenceOutcome, ToolApprovalScope, ToolApprovalScopeProject, approval_preview_bytes, grant_options_for,
    sanitize_approval_label,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentPrincipal, BuildThreadMessageInput, CallerPrincipal, InteractionMode, PrincipalExchange, RuntimeMode, ThreadHeadQuery, build_thread_message,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, argument_problems, clip_text, ok, to_safe_tool_error};
use orq_mcp_2::mcp::addressing::{CanonicalProject, TargetClass, canonical_project, project_names_for};
use orq_mcp_4::mcp::reads::read_thread_head;
use orq_mcp_6::mcp::daemon_api::with_principal;
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, ApprovalCancelReason, ApprovalOutcome, ApprovalPort, ApprovalPreview, ApprovalRequest, ApprovedOutcome, Audience,
    CallApproval, CallApprovalOutcome, CallContext, CallTurn, CommitGrant, GrantQuery, NowFn, ScopeClaim, ScopeContext, ThreadCaller, ToolArgs,
    ToolCaller, ToolRunResult, WorkflowInGrant, WorkspaceTarget,
};
use orq_mcp_catalog_2::mcp::catalog::tool_by_name;
use orq_mcp_gate_1::mcp::gate::policy::{GateCard, GateDecision, GateFacts, GateInput, gate};
use orq_mcp_gate_1::mcp::gate::scope::gate_facts;
use orq_mcp_gate_1::mcp::gate::turn_policy::{NEW_SESSION, assert_exchange_room, assert_target_mode_not_broader, caused_by_for};
use orq_session_tools_1::session_tools::contract::SessionSecretRequests;
use rt::abort::AbortSignal;
use rt::{LocalBoxFuture, Result, console, json, sort, str16};
use serde_json::{Map, Value};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use zod::{Schema, ZodRawShape, z};

/// Production wiring, set by the daemon's start-up: read at call time, so the order the wiring runs in does not matter. Tests pass their
/// own through [`ExecutorDeps`]. Every chat tool is on in every chat: there is no per-chat tool switch.
#[derive(Default)]
pub struct ExecutorPorts {
    approvals: RefCell<Option<Rc<dyn ApprovalPort>>>,
}

impl ExecutorPorts {
    /// Cards and grants; `None`: every card is refused (fail closed).
    pub fn approvals(&self) -> Option<Rc<dyn ApprovalPort>> {
        self.approvals.borrow().clone()
    }

    /// `ports.approvals = port`.
    pub fn set_approvals(&self, port: Option<Rc<dyn ApprovalPort>>) {
        let _previous = self.approvals.replace(port);
    }
}

thread_local! {
    static EXECUTOR_PORTS: Rc<ExecutorPorts> = Rc::default();
}

/// TS's `executorPorts`: the daemon's one instance. Every call returns the same one.
pub fn executor_ports() -> Rc<ExecutorPorts> {
    EXECUTOR_PORTS.with(Rc::clone)
}

/// [`ExecutorDeps::lookup`].
pub type ToolLookup = Rc<dyn Fn(&str, Audience) -> Option<AnyOrquesterTool>>;
/// [`ExecutorDeps::refresh_caller`].
pub type RefreshCaller = Rc<dyn Fn(ThreadCaller) -> LocalBoxFuture<'static, Result<ThreadCaller>>>;

/// The executor's seams; `Default` is TS's `{}`, the production wiring.
#[derive(Clone, Default)]
pub struct ExecutorDeps {
    /// The tools by name for an audience (default: the catalog).
    pub lookup: Option<ToolLookup>,
    /// `None` (TS `undefined`): [`executor_ports`]'s at call time. `Some(None)` (TS `null`): no port, every card is refused.
    pub approvals: Option<Option<Rc<dyn ApprovalPort>>>,
    /// The caller as it is NOW (mode, planning): the gate re-runs on it after a card (§13).
    pub refresh_caller: Option<RefreshCaller>,
    pub secret_requests: Option<Rc<dyn SessionSecretRequests>>,
    /// Default: `rt::time::now_ms`.
    pub now: Option<NowFn>,
    /// Default: a random UUID.
    pub new_id: Option<Rc<dyn Fn() -> String>>,
}

impl ExecutorDeps {
    /// `deps.approvals === undefined ? executorPorts.approvals : deps.approvals`.
    fn port(&self) -> Option<Rc<dyn ApprovalPort>> {
        self.approvals.clone().unwrap_or_else(|| executor_ports().approvals())
    }
}

/// The `call` of [`execute_tool_call`].
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub name: String,
    /// Unchecked. `None` (TS `undefined`) and null read as `{}`.
    pub arguments: Option<Value>,
}

impl ToolCall {
    /// `{ name, arguments }`.
    pub fn new(name: impl Into<String>, arguments: impl Into<Option<Value>>) -> Self {
        Self { name: name.into(), arguments: arguments.into() }
    }
}

/// Who calls, and through what.
#[derive(Clone)]
pub struct CallEnv {
    pub caller: ToolCaller,
    /// The transport's in-process API (unbound): the executor binds the principal.
    pub api: Rc<dyn DaemonApi>,
    pub signal: AbortSignal,
    /// External callers: the principal the transport minted (`{kind: "external", credentialId}`).
    pub principal: Option<CallerPrincipal>,
}

// Schemas per audience

/// The keys an audience never sees: the other audience's only-inputs.
pub fn stripped_keys(tool: &AnyOrquesterTool, audience: Audience) -> &[String] {
    match audience {
        Audience::External => &tool.chat_only_input,
        Audience::Chat => &tool.external_only_input,
    }
}

/// The tool's input shape as `audience` is served it.
pub fn audience_shape(tool: &AnyOrquesterTool, audience: Audience) -> ZodRawShape {
    let stripped = stripped_keys(tool, audience);
    tool.input.iter().filter(|(key, _)| !stripped.contains(key)).map(|(key, schema)| (key.clone(), schema.clone())).collect()
}

/// A tool's strict schemas. The `Weak` keeps the tool's address its own for as long as the entry is there.
struct ToolSchemas {
    tool: Weak<orq_mcp_catalog_1::mcp::catalog::contract::OrquesterTool>,
    by_audience: HashMap<Audience, Schema>,
}

thread_local! {
    static SCHEMAS: RefCell<HashMap<usize, ToolSchemas>> = RefCell::default();
}

/// The strict schema one audience's arguments are parsed with (unknown and stripped keys refused). Built once per tool and audience.
pub fn audience_schema(tool: &AnyOrquesterTool, audience: Audience) -> Schema {
    SCHEMAS.with_borrow_mut(|schemas| {
        let key = Rc::as_ptr(tool).addr();
        if !schemas.contains_key(&key) {
            schemas.retain(|_, entry| entry.tool.strong_count() > 0);
        }
        let entry = schemas.entry(key).or_insert_with(|| ToolSchemas { tool: Rc::downgrade(tool), by_audience: HashMap::new() });
        entry.by_audience.entry(audience).or_insert_with(|| z::object(audience_shape(tool, audience)).strict()).clone()
    })
}

/// The description one audience reads: the shared text plus that audience's note.
pub fn audience_description(tool: &AnyOrquesterTool, audience: Audience) -> String {
    let note = match audience {
        Audience::External => &tool.external_note,
        Audience::Chat => &tool.chat_note,
    };
    match json::non_empty(note.as_deref()) {
        Some(note) => format!("{} {note}", tool.description),
        None => tool.description.clone(),
    }
}

// Helpers

/// What a cancelled call answers; a card withdrawn by a restart says so (the agent may call again later).
fn cancelled(reason: Option<ApprovalCancelReason>) -> CallToolResult {
    let message = match reason {
        Some(ApprovalCancelReason::Restarting) => {
            "The call was cancelled: Orquester is restarting, and its approval card was withdrawn. Call it again once Orquester is back."
        }
        Some(ApprovalCancelReason::Closed) => "The call was cancelled: this chat was closed.",
        Some(ApprovalCancelReason::Aborted) | None => "The call was cancelled.",
    };
    to_safe_tool_error(&ToolError::new("CANCELLED", message).into()).into()
}

fn permission_denied(message: String) -> rt::Error {
    ToolError::new("PERMISSION_DENIED", message).into()
}

/// SHA-256 (hex) of a value's canonical JSON (sorted keys).
pub fn arguments_hash(value: &Value) -> String {
    fn canonical(value: &Value) -> Value {
        match value {
            Value::Array(items) => items.iter().map(canonical).collect(),
            Value::Object(fields) => {
                let mut keys: Vec<&String> = fields.keys().collect();
                sort::sort(&mut keys);
                let mut sorted: Map<String, Value> =
                    keys.into_iter().filter_map(|key| Some((key.clone(), canonical(fields.get(key)?)))).collect();
                json::order_keys(&mut sorted);
                Value::Object(sorted)
            }
            value => value.clone(),
        }
    }
    rt::crypto::sha256_hex(json::stringify(&canonical(value)))
}

fn agent_label(agent_id: &str) -> &str {
    match agent_id {
        "claude" => "Claude",
        "codex" => "Codex",
        "grok" => "Grok",
        "opencode" => "OpenCode",
        other => other,
    }
}

/// The agent's own reason (`reason` on every Admin tool), when the arguments carry one.
fn agent_reason(args: &ToolArgs) -> Option<String> {
    let reason = args.get("reason")?.as_str().filter(|reason| !str16::trim(reason).is_empty())?;
    Some(clip_text(reason, TOOL_APPROVAL_REASON_MAX_CHARS as i64))
}

/// The project's `workspace/project` label, for headers and cards.
async fn project_label(api: &dyn DaemonApi, project_path: &str) -> String {
    let project = if project_path.is_empty() { None } else { canonical_project(api, project_path).await };
    project.map_or(String::new(), |project| format!("{}/{}", project.workspace, project.name))
}

/// Each workspace's git account label (best effort: a card names what it can).
async fn git_account_labels(api: &Rc<dyn DaemonApi>) -> HashMap<String, String> {
    let mut labels = HashMap::new();
    let read = |path: &'static str| {
        let api = api.clone();
        async move { api.request(DaemonMethod::Get, path, Default::default()).await }
    };
    let Ok(answers) = rt::promise::all([read("/api/workspaces"), read("/api/accounts")]).await else { return labels };
    let [workspaces, accounts] = &answers[..] else { return labels };
    let Some(rows) = workspaces.body.as_array().filter(|_| workspaces.status < 400) else { return labels };
    let accounts = accounts.body.as_array().filter(|_| accounts.status < 400).map_or(&[][..], Vec::as_slice);
    let by_id: HashMap<&str, &str> =
        accounts.iter().filter_map(|account| Some((json::get_str(account, &["id"])?, json::get_str(account, &["label"])?))).collect();
    for workspace in rows {
        let label = json::get_str(workspace, &["gitAccount", "label"])
            .or_else(|| by_id.get(json::non_empty(json::get_str(workspace, &["gitAccountId"]))?).copied());
        if let (Some(name), Some(label)) = (json::get_str(workspace, &["name"]), json::non_empty(label)) {
            labels.insert(name.to_owned(), label.to_owned());
        }
    }
    labels
}

/// The card a boundary decision opens when the tool has no `approval` of its own.
fn boundary_preview(tool: &AnyOrquesterTool, caller: &ThreadCaller, args: &ToolArgs, decision: &GateCard, place: &str) -> ApprovalPreview {
    let agent = agent_label(caller.agent_id.as_str());
    let sections = vec![
        ApprovalPreviewSection::Text { title: None, text: format!("{agent} asks for {} with {}.", decision.reason, tool.name), partial: None },
        ApprovalPreviewSection::Code {
            title: "Arguments".to_owned(),
            language: Some("json".to_owned()),
            text: json::stringify_pretty(args, 2),
            partial: None,
            sha256: None,
        },
    ];
    let within = if place.is_empty() { String::new() } else { format!(" in {place}") };
    let scope_label = if place.is_empty() { "Another project" } else { place }.to_owned();
    ApprovalPreview { title: format!("{agent} wants to use {}{within}", tool.title), scope_label, sections, ..Default::default() }
}

// The executor

/// What one call learned about its Orquester card or grant: the tool row's `toolApproval` reference (§7.3).
#[derive(Default)]
struct CallRecord {
    reference: Option<ToolApprovalReference>,
}

/// The result with the call's `toolApproval` reference (§7.1 "After", §7.3): in `structuredContent` (Codex keeps it) and as one more JSON
/// text block (Claude, Grok and OpenCode keep only the text), where the host's slimming finds it (`session_tool_references`). No
/// arguments, no secrets: ids, kind, family, the card's title, the outcome and the user's deny reason.
pub fn with_approval_reference(mut result: CallToolResult, reference: &ToolApprovalReference) -> CallToolResult {
    let reference = Map::from_iter([(TOOL_APPROVAL_REFERENCE_KEY.to_owned(), json::to_value(reference))]);
    result.content.push(ContentBlock::text(json::stringify(&reference)));
    result.structured_content.get_or_insert_default().extend(reference);
    result
}

/// Runs one tool call from lookup to result. Never fails: a refusal or an error is a coded `isError` result.
pub async fn execute_tool_call(deps: &ExecutorDeps, call: ToolCall, env: CallEnv) -> CallToolResult {
    let mut record = CallRecord::default();
    let signal = env.signal.clone();
    let result = match execute(deps, call, env, &mut record).await {
        Ok(result) => result,
        // A wait that ended because the caller went away is a cancellation, not a failure.
        Err(error) if signal.aborted() && !error.is::<ToolError>() => cancelled(None),
        Err(error) => to_safe_tool_error(&error).into(),
    };
    match &record.reference {
        Some(reference) => with_approval_reference(result, reference),
        None => result,
    }
}

/// A result is a record with a `content` array (a tool built it itself: an image, a text), whichever way it was made.
fn as_call_tool_result(result: ToolRunResult) -> Result<ToolRunResult> {
    match result {
        ToolRunResult::Object(object) if object.get("content").is_some_and(Value::is_array) => {
            json::from_value(Value::Object(object)).map(ToolRunResult::Result)
        }
        result => Ok(result),
    }
}

/// The card an approved call passed, for what follows its run.
struct PassedCard {
    preview: Option<ApprovalPreview>,
    family: ApprovalFamily,
}

async fn execute(deps: &ExecutorDeps, call: ToolCall, env: CallEnv, record: &mut CallRecord) -> Result<CallToolResult> {
    let CallEnv { mut caller, api: unbound, signal, principal } = env;
    let audience = if caller.is_external() { Audience::External } else { Audience::Chat };
    let tool = match &deps.lookup {
        Some(lookup) => lookup(&call.name, audience),
        None => tool_by_name(&call.name, Some(audience)),
    };
    let Some(tool) = tool else {
        return Err(ToolError::new("TOOL_NOT_FOUND", format!("No tool named {}.", clip_text(&call.name, MAX_ECHO_CHARS))).into());
    };

    let arguments = call.arguments.filter(|arguments| !arguments.is_null()).unwrap_or_else(|| Value::Object(Map::new()));
    let mut args: ToolArgs = match audience_schema(&tool, audience).safe_parse_async(&arguments).await {
        Ok(Value::Object(args)) => args,
        Ok(_) => Map::new(), // an object schema gives an object
        Err(error) => return Err(ToolError::new("INVALID_ARGUMENT", argument_problems(&tool.name, &error)).into()),
    };
    if signal.aborted() {
        return Ok(cancelled(None));
    }

    // The agent principal names the caller's canonical project root, or "" when it has none. An unreadable one counts as none (no
    // grants, every target "other"): fail closed.
    let own_project = match caller.thread().filter(|caller| !caller.project_path.is_empty()) {
        Some(caller) => canonical_project(&*unbound, &caller.project_path).await,
        None => None,
    };
    let principal = match &caller {
        ToolCaller::Thread(caller) => CallerPrincipal::Agent(AgentPrincipal {
            thread_id: caller.thread_id.clone(),
            project_path: own_project.as_ref().map(|project| project.canonical.clone()).unwrap_or_default(),
            agent: Some(caller.agent_id.as_str().to_owned()),
            title: Some(caller.title.clone()),
            exchange: caller.exchange.as_ref().map(|exchange| PrincipalExchange { id: exchange.id.clone(), hop: exchange.hop }),
        }),
        ToolCaller::External => principal.unwrap_or(CallerPrincipal::External { credential_id: None }),
    };
    let api = with_principal(unbound, principal);
    let now = deps.now.clone().unwrap_or_else(|| Rc::new(rt::time::now_ms));
    let scope_ctx = ScopeContext { api: api.clone(), signal: signal.clone(), now, caller: caller.clone() };

    let scope = tool.scope(args.clone(), scope_ctx.clone()).await?;
    let mut approval: Option<CallApproval> = None;
    let mut card: Option<PassedCard> = None;

    if let ToolCaller::Thread(thread) = &caller {
        // A per-call tier sees the arguments AND the resolved scope (what `scope` looked up); one value for the gate, the card, grant
        // options and the turn policy.
        let tier = tool.tier.resolve(&args, &scope)?;
        let admin_family = tool.admin_family.as_ref().map(|family| family.resolve(&args, &scope)).transpose()?;
        // A per-call spend (devices: a rental only some calls need) is decided once, like the tier.
        let spend_family = tool.spend_family.resolve(&args, &scope)?;
        let facts = gate_facts(&*api, thread, &scope).await?;
        let gate_input = |who: &ThreadCaller| GateInput {
            tool: tool.name.clone(),
            tier,
            admin_family,
            plan_safe: tool.plan_safe,
            // boxes: a tool that spends money cards in every mode.
            spend_family,
            caller: who.clone(),
            scope: scope.clone(),
            facts: facts.clone(),
        };
        match gate(&gate_input(thread)) {
            GateDecision::Allow => {}
            GateDecision::Deny { code, message } => return Err(ToolError::new(code.as_str(), message).into()),
            GateDecision::Card(decision) => {
                let outcome = pass_card(deps, &tool, &args, thread, &scope, &decision, &facts, &scope_ctx, own_project.as_ref()).await?;
                let passed = match outcome {
                    CardOutcome::Passed(passed) => passed,
                    CardOutcome::Refused { error, reference } => {
                        record.reference = Some(reference);
                        return Err(error.into());
                    }
                    CardOutcome::Cancelled { reason, reference } => {
                        record.reference = Some(reference);
                        return Ok(cancelled(reason));
                    }
                };
                record.reference = Some(passed.reference.clone());
                let mut granted = passed.approval.clone();
                let shown = PassedCard { preview: passed.preview.clone(), family: passed.family };
                args = passed.frozen_args.clone();
                // §13: the caller may have changed while the card waited (now planning, a narrower mode): the gate re-runs on it, and the
                // call proceeds as the caller is now. A card it would raise again is the one the user just answered. A grant the user
                // chose is recorded only AFTER this passes: a call refused here leaves no grant (and no sub-workflows joined to one) behind.
                let current = match &deps.refresh_caller {
                    Some(refresh) => refresh(thread.clone()).await?,
                    None => thread.clone(),
                };
                if let GateDecision::Deny { code, message } = gate(&gate_input(&current)) {
                    record.reference = Some(without_chosen_grant(&passed));
                    return Err(ToolError::new(code.as_str(), message).into());
                }
                // A grant is honoured only while the caller is full-access and not workflow-owned (§7.6): re-checked on the caller as it is
                // now, closing the race with a mode change.
                if granted.outcome == CallApprovalOutcome::Granted && (current.runtime_mode != RuntimeMode::FullAccess || current.workflow_owned) {
                    return Err(permission_denied(format!(
                        "{}: the grant covering it applies only while this chat is in Full access. Call it again to ask the user.",
                        tool.name
                    )));
                }
                if let Some(commit) = &passed.commit_grant {
                    if let Some(committed) = commit.call().await.unwrap_or(None) {
                        granted.grant_id = Some(committed.grant_id.clone());
                        record.reference = Some(ToolApprovalReference {
                            grant_id: Some(committed.grant_id),
                            grant_scope: Some(committed.grant_scope),
                            ..passed.reference
                        });
                        record_children_in_grant(deps, &current, &shown, &granted).await;
                    } else {
                        // No grant could be recorded (the chat left Full access meanwhile): the user's approval of this one call stands;
                        // nothing is granted.
                        granted.grant_id = None;
                        record.reference = Some(without_chosen_grant(&passed));
                    }
                } else if passed.grant_chosen {
                    // A port that recorded the grant at answer time (test doubles): its children join it now.
                    record_children_in_grant(deps, &current, &shown, &granted).await;
                }
                approval = Some(granted);
                card = Some(shown);
                caller = ToolCaller::Thread(current);
            }
        }
    }

    let turn = turn_for(deps, &tool, &caller, &scope, &*api).await?;
    let ctx = CallContext {
        scope: Some(scope),
        secret_requests: deps.secret_requests.clone(),
        approval: approval.clone(),
        ..CallContext::new(ScopeContext { caller: caller.clone(), ..scope_ctx }, turn)
    };
    if signal.aborted() {
        return Ok(cancelled(None));
    }
    let result = as_call_tool_result(tool.run(args, ctx).await?)?;
    if let (Some(card), Some(approval), Some(who)) = (&card, &approval, caller.thread()) {
        after_approved_run(deps, who, card, approval, &result).await;
    }
    Ok(match result {
        ToolRunResult::Result(result) => result,
        ToolRunResult::Object(object) => ok(object),
    })
}

// Cards and grants

/// A call that may run.
struct Passed {
    approval: CallApproval,
    preview: Option<ApprovalPreview>,
    family: ApprovalFamily,
    frozen_args: ToolArgs,
    reference: ToolApprovalReference,
    /// The user chose a grant on this card (T10: sub-workflows join that grant).
    grant_chosen: bool,
    /// Records the chosen grant (the real port defers it until the post-card gate re-run passed).
    commit_grant: Option<CommitGrant>,
}

enum CardOutcome {
    Passed(Passed),
    Refused { error: ToolError, reference: ToolApprovalReference },
    Cancelled { reason: Option<ApprovalCancelReason>, reference: ToolApprovalReference },
}

#[allow(clippy::too_many_arguments)]
async fn pass_card(
    deps: &ExecutorDeps,
    tool: &AnyOrquesterTool,
    args: &ToolArgs,
    caller: &ThreadCaller,
    scope: &ScopeClaim,
    decision: &GateCard,
    facts: &GateFacts,
    ctx: &ScopeContext,
    own_project: Option<&CanonicalProject>,
) -> Result<CardOutcome> {
    let port = deps.port();
    // What runs is what was shown: a deep copy nothing can change, hashed (§7.2).
    let frozen_args = args.clone();
    let hash = arguments_hash(&Value::Object(frozen_args.clone()));
    let away = facts.targets.iter().find(|target| target.class != TargetClass::Own);
    let away_workspace = facts
        .pending_targets
        .first()
        .or_else(|| facts.workspace_targets.iter().find(|target| target.class != TargetClass::Own))
        .map(|target| &target.workspace)
        .filter(|workspace| !workspace.is_empty());
    let where_label = match (away, facts.unknown_targets.first(), away_workspace) {
        (Some(target), ..) => project_label(&*ctx.api, &target.project).await,
        (None, Some(unknown), _) => format!("{unknown} (no longer a project)"),
        (None, None, Some(workspace)) => format!("workspace {workspace}"),
        (None, None, None) => String::new(),
    };

    let admin = decision.approval_kind == ApprovalKind::Admin;
    let boundary = decision.approval_kind == ApprovalKind::Boundary;
    // boxes: a spend card is never covered by, nor offers, a grant (the owner approves every one).
    let spend = decision.approval_kind == ApprovalKind::Spend;
    let preview = match tool.approval(frozen_args.clone(), ctx.clone()) {
        Some(preview) => Some(preview.await?),
        None if admin || spend => return Err(permission_denied(format!("{} is not available: it has no approval preview.", tool.name))),
        None => None,
    };
    // The computed family (`admin_family(args, scope)`, the gate's) is the call's: a preview may only make it STRICTER, a family offering a
    // strict subset of its grant scopes (e.g. desktops → one never granted), never a different or more grantable one. (A preview that finds
    // the call less safe than scope did also has `ungrantable` / `workflow_referenced_prompt`.)
    let family = if admin { stricter_family(decision.family, preview.as_ref().and_then(|preview| preview.family)) } else { decision.family };
    let ungrantable = preview.as_ref().is_some_and(|preview| preview.ungrantable == Some(true));
    let workflow_id = json::non_empty(preview.as_ref().and_then(|preview| preview.workflow_id.as_deref())).map(str::to_owned);
    let referenced_prompt = preview.as_ref().is_some_and(|preview| preview.workflow_referenced_prompt == Some(true));
    let target_project_path = json::non_empty(decision.target_project_path.as_deref()).map(str::to_owned);
    let pins = preview.as_ref().and_then(|preview| preview.pins.clone());

    // A grant covers the call without a card (full-access, non workflow-owned callers only; §7.6). Grants are recorded for the caller's
    // canonical project: without one, none can match (skip the read).
    if let (Some(port), Some(own_project), false, false) = (&port, own_project, ungrantable, spend) {
        let query = GrantQuery {
            family: family.as_str().to_owned(),
            caller_runtime_mode: caller.runtime_mode.as_str().to_owned(),
            workflow_owned: caller.workflow_owned,
            thread_id: caller.thread_id.clone(),
            project_path: own_project.canonical.clone(),
            // Canonical, as the caller's own `project_path` is (§7.6: Admin only inside the caller's project). An unclassifiable target is
            // never the caller's project: no Admin grant covers it.
            projects: if admin {
                facts.targets.iter().map(|target| &target.project).chain(&facts.unknown_targets).cloned().collect()
            } else {
                vec![]
            },
            pending_projects: Some(scope.pending_projects.as_ref().map_or(0, Vec::len) as i64),
            // Workspace-level data is outside the caller's project: an Admin grant never covers it.
            workspace_targets: Some(facts.workspace_targets.len() as i64),
            target_project_path: target_project_path.clone(),
            workflow_id: workflow_id.clone(),
            workflow_referenced_prompt: referenced_prompt.then_some(true),
        };
        let mut grant = port.find_grant(&query).await?;
        // Every other workflow the call runs (sub-workflows), and every workflow that runs this one (callers: a change here changes what they
        // run), must be covered by that same grant.
        if let (Some(found), Some(preview)) = (&grant, &preview) {
            let id = found.id.clone();
            for other in preview.child_workflow_ids.iter().chain(&preview.caller_workflow_ids).flatten() {
                let covering = port.find_grant(&GrantQuery { workflow_id: Some(other.clone()), ..query.clone() }).await?;
                if covering.is_none_or(|covering| covering.id != id) {
                    grant = None;
                    break;
                }
            }
        }
        if let Some(grant) = grant {
            let title = preview.as_ref().map_or(&tool.title, |preview| &preview.title);
            let reference = ToolApprovalReference {
                approval_id: None,
                kind: decision.approval_kind,
                family,
                title: sanitize_approval_label(title, None),
                outcome: ToolApprovalReferenceOutcome::Granted,
                grant_id: Some(grant.id.clone()),
                grant_scope: ToolApprovalGrantScope::from_name(&grant.scope),
                reason: None,
            };
            let approval = CallApproval { grant_id: Some(grant.id), pins, ..CallApproval::new(CallApprovalOutcome::Granted) };
            return Ok(CardOutcome::Passed(Passed {
                approval,
                preview,
                family,
                frozen_args,
                reference,
                grant_chosen: false,
                commit_grant: None,
            }));
        }
    }

    let shown = preview.clone().unwrap_or_else(|| boundary_preview(tool, caller, &frozen_args, decision, &where_label));
    if approval_preview_bytes(&shown.sections) > TOOL_APPROVAL_FULL_PREVIEW_MAX_BYTES {
        let message = "The change is too large to show the user in one approval card. Split the change into smaller calls.";
        return Err(ToolError::new("PREVIEW_TOO_LARGE", message).into());
    }
    let Some(port) = port else {
        return Err(permission_denied(format!("{} needs the user's approval, and approval cards are not available right now.", tool.name)));
    };

    let labels = git_account_labels(&ctx.api).await;
    let mut projects: Vec<ToolApprovalScopeProject> = Vec::new();
    let mut named = |path: &str, workspace: &str| {
        if !projects.iter().any(|project| project.path == path) {
            let git_account_label = labels.get(workspace).cloned();
            projects.push(ToolApprovalScopeProject { path: path.to_owned(), workspace: workspace.to_owned(), git_account_label });
        }
    };
    // A boundary card names the caller's own project and identity beside the targets (§5.2: a cross-workspace action runs with the other
    // workspace's identity, which the user compares).
    if let Some(own_project) = own_project.filter(|_| boundary) {
        named(&own_project.canonical, &own_project.workspace);
    }
    for target in facts.targets.iter().filter(|target| admin || target.class != TargetClass::Own) {
        named(&target.project, &target.workspace);
    }
    for path in &facts.unknown_targets {
        named(path, &project_names_for(path, &ctx.api.workspaces_dir()).workspace.unwrap_or_default());
    }
    // A workflow other workflows run: a grant chosen here could cover it only if the chat's grant already covers every one of them (one grant
    // for all), otherwise the card offers none.
    let callers_covered = match own_project {
        Some(own_project) => callers_in_one_grant(&*port, caller, &own_project.canonical, family, preview.as_ref()).await?,
        None => false,
    };
    // A grant is recorded for the caller's canonical project: none without one (`find_grant` never honours project path ""); a cross-project
    // grant needs its single target.
    let targetless = boundary && decision.family == ApprovalFamily::CrossProject && target_project_path.is_none();
    let grant_options = if spend || own_project.is_none() || ungrantable || !callers_covered || targetless {
        vec![]
    } else {
        grant_options_for(&GrantOptionsInput {
            family,
            caller_runtime_mode: caller.runtime_mode,
            workflow_owned: caller.workflow_owned,
            cross_project: decision.cross_project,
            workflow_referenced_prompt: referenced_prompt,
        })
    };
    let request = ApprovalRequest {
        thread_id: caller.thread_id.clone(),
        caller_project_path: own_project.map(|project| project.canonical.clone()).unwrap_or_default(),
        tool: tool.name.clone(),
        kind: decision.approval_kind,
        family,
        title: sanitize_approval_label(&shown.title, None),
        scope: ToolApprovalScope { label: sanitize_approval_label(&shown.scope_label, None), projects: Some(projects).filter(|projects| !projects.is_empty()) },
        reason: agent_reason(&frozen_args),
        sections: shown.sections,
        secret_fields: shown.secret_fields.unwrap_or_default(),
        grant_options,
        workflow_id,
        target_project_path,
        workflow_referenced_prompt: referenced_prompt.then_some(true),
        pending_projects: scope.pending_projects.clone().filter(|pending| !pending.is_empty()),
        workspace_targets: Some(&facts.workspace_targets)
            .filter(|targets| !targets.is_empty())
            .map(|targets| targets.iter().map(|target| WorkspaceTarget { workspace: target.workspace.clone() }).collect()),
        remember_option: shown.remember_option.clone(),
        delivered: caller.delivered.clone(),
    };
    let (kind, title) = (request.kind, request.title.clone());
    let outcome = port.request(request, ctx.signal.clone()).await?;
    let mut reference = ToolApprovalReference {
        approval_id: json::non_empty(Some(outcome.approval_id())).map(str::to_owned),
        kind,
        family,
        title,
        outcome: outcome.outcome().into(),
        grant_id: None,
        grant_scope: None,
        reason: None,
    };
    match &outcome {
        ApprovalOutcome::Approved(approved) => {
            reference.grant_id = json::non_empty(approved.grant_id.as_deref()).map(str::to_owned);
            reference.grant_scope = approved.grant_scope.filter(|_| reference.grant_id.is_some());
        }
        ApprovalOutcome::Denied { reason, .. } => {
            reference.reason = json::non_empty(reason.as_deref()).map(|reason| clip_text(reason, TOOL_APPROVAL_DENY_REASON_MAX_CHARS as i64));
        }
        ApprovalOutcome::TimedOut { .. } | ApprovalOutcome::Cancelled { .. } => {}
    }
    // The user answered: the row keeps that answer even when the call is refused for staleness.
    if arguments_hash(&Value::Object(frozen_args.clone())) != hash {
        let error = ToolError::new("PREVIEW_STALE", "The arguments changed after the card opened; nothing was done.");
        return Ok(CardOutcome::Refused { error, reference });
    }
    Ok(match outcome {
        ApprovalOutcome::Approved(ApprovedOutcome { approval_id, grant_id, grant_chosen, commit_grant, secrets, remember, .. }) => {
            CardOutcome::Passed(Passed {
                approval: CallApproval {
                    outcome: CallApprovalOutcome::Approved,
                    approval_id: Some(approval_id),
                    grant_id: grant_id.filter(|id| !id.is_empty()),
                    secrets,
                    remember: remember && shown.remember_option.is_some(),
                    pins,
                },
                preview,
                family,
                frozen_args,
                reference,
                grant_chosen: grant_chosen.is_some(),
                commit_grant: commit_grant.filter(|_| grant_chosen.is_some()),
            })
        }
        ApprovalOutcome::Denied { .. } => {
            let message = match &reference.reason {
                Some(reason) => format!("The user denied {}: \"{reason}\". Don't retry; ask the user.", tool.name),
                None => format!("The user denied {}. Don't retry; ask the user.", tool.name),
            };
            CardOutcome::Refused { error: ToolError::new("APPROVAL_DENIED", message), reference }
        }
        ApprovalOutcome::TimedOut { .. } => {
            let message = format!("Nobody answered the approval card for {} in time. Don't retry; ask the user.", tool.name);
            CardOutcome::Refused { error: ToolError::new("APPROVAL_TIMEOUT", message), reference }
        }
        ApprovalOutcome::Cancelled { reason, .. } => CardOutcome::Cancelled { reason, reference },
    })
}

/// Whether every workflow that runs the card's workflow as a sub-workflow (`caller_workflow_ids`) is covered by one and the same grant of
/// this chat (the one a grant chosen on the card extends). True when there are none.
async fn callers_in_one_grant(
    port: &dyn ApprovalPort,
    caller: &ThreadCaller,
    project_path: &str,
    family: ApprovalFamily,
    preview: Option<&ApprovalPreview>,
) -> Result<bool> {
    let mut id: Option<String> = None;
    for workflow_id in preview.and_then(|preview| preview.caller_workflow_ids.as_ref()).into_iter().flatten() {
        let query = GrantQuery {
            family: family.as_str().to_owned(),
            caller_runtime_mode: caller.runtime_mode.as_str().to_owned(),
            workflow_owned: caller.workflow_owned,
            thread_id: caller.thread_id.clone(),
            project_path: project_path.to_owned(),
            projects: vec![],
            pending_projects: Some(0),
            workspace_targets: Some(0),
            workflow_id: Some(workflow_id.clone()),
            ..Default::default()
        };
        let Some(grant) = port.find_grant(&query).await? else { return Ok(false) };
        if id.as_ref().is_some_and(|id| grant.id != *id) {
            return Ok(false);
        }
        id = Some(grant.id);
    }
    Ok(true)
}

/// The tool row's reference without the grant a card chose but that was never recorded.
fn without_chosen_grant(passed: &Passed) -> ToolApprovalReference {
    let reference = passed.reference.clone();
    if passed.commit_grant.is_none() {
        return reference;
    }
    ToolApprovalReference { grant_id: None, grant_scope: None, ..reference }
}

/// `asked` when it offers a strict subset of `computed`'s grant scopes (`GRANT_TABLE`), else `computed`.
fn stricter_family(computed: ApprovalFamily, asked: Option<AdminFamily>) -> ApprovalFamily {
    let Some(asked) = asked.map(ApprovalFamily::from).filter(|asked| *asked != computed) else { return computed };
    let scopes = |family: ApprovalFamily| GRANT_TABLE.get(&family).map_or(&[][..], Vec::as_slice);
    let (mine, theirs) = (scopes(computed), scopes(asked));
    if theirs.len() < mine.len() && theirs.iter().all(|scope| mine.contains(scope)) { asked } else { computed }
}

/// After an APPROVED Admin call of the `workflows` family that created a workflow (no `preview.workflow_id`; the result names `workflowId`)
/// whose outcome named a grant (`grant_id`: the one the user chose on the card, or the one the card said the create joins): add the new id to
/// that grant (§7.6), so its later updates, runs and deletes are covered. Without the outcome's `grant_id` nothing joins (ruling: approving
/// once never widens a standing grant).
async fn after_approved_run(deps: &ExecutorDeps, caller: &ThreadCaller, card: &PassedCard, approval: &CallApproval, result: &ToolRunResult) {
    let named = json::non_empty(card.preview.as_ref().and_then(|preview| preview.workflow_id.as_deref())).is_some();
    if card.family != ApprovalFamily::Workflows || named || approval.outcome != CallApprovalOutcome::Approved {
        return;
    }
    let Some(grant_id) = json::non_empty(approval.grant_id.as_deref()) else { return };
    let record = match result {
        ToolRunResult::Object(object) => Some(object),
        ToolRunResult::Result(result) if result.is_error == Some(true) => return,
        ToolRunResult::Result(result) => result.structured_content.as_ref(),
    };
    let workflow_id = record.and_then(|record| record.get("workflowId")).and_then(Value::as_str);
    if let (Some(workflow_id), Some(port)) = (workflow_id, deps.port()) {
        record_in_grant(&*port, caller, workflow_id, grant_id, "a workflow").await;
    }
}

/// A `workflows` card the user approved WITH an explicit grant choice (`grant_chosen`; never approve-once, never a create joining the chat's
/// grant), for a workflow that runs sub-workflows (`preview.child_workflow_ids`, each named on the card): the grant the user made covers those
/// children too, so it can ever take effect (§7.6: the grant rule above needs them all).
async fn record_children_in_grant(deps: &ExecutorDeps, caller: &ThreadCaller, card: &PassedCard, approval: &CallApproval) {
    if card.family != ApprovalFamily::Workflows || approval.outcome != CallApprovalOutcome::Approved {
        return;
    }
    let Some(grant_id) = json::non_empty(approval.grant_id.as_deref()) else { return };
    let Some(children) = card.preview.as_ref().and_then(|preview| preview.child_workflow_ids.as_ref()).filter(|children| !children.is_empty()) else {
        return;
    };
    let Some(port) = deps.port() else { return };
    for workflow_id in children {
        record_in_grant(&*port, caller, workflow_id, grant_id, "a sub-workflow").await;
    }
}

async fn record_in_grant(port: &dyn ApprovalPort, caller: &ThreadCaller, workflow_id: &str, grant_id: &str, what: &str) {
    let input = WorkflowInGrant {
        thread_id: caller.thread_id.clone(),
        caller_project_path: caller.project_path.clone(),
        workflow_id: workflow_id.to_owned(),
        grant_id: grant_id.to_owned(),
    };
    if let Err(error) = port.record_workflow_in_grant(input).await {
        console::error(&format!("[mcp] could not record {what} in its grant {}", error.message()));
    }
}

// Turn policy and the exchange (§5.3, §8.4)

async fn turn_for(deps: &ExecutorDeps, tool: &AnyOrquesterTool, caller: &ToolCaller, scope: &ScopeClaim, api: &dyn DaemonApi) -> Result<CallTurn> {
    // External turns carry no `caused_by` (a fresh exchange) and no provenance header.
    let ToolCaller::Thread(caller) = caller else { return Ok(CallTurn::external()) };
    let from_project = if caller.workspace.is_empty() || caller.project_path.is_empty() {
        None
    } else {
        Some(format!("{}/{}", caller.workspace, rt::path::basename(&caller.project_path)))
    };
    let (title, session_id) = (caller.title.clone(), caller.thread_id.clone());
    let mut turn = CallTurn {
        interaction_mode: if caller.planning { InteractionMode::Plan } else { InteractionMode::Default },
        provenance: Rc::new(move |origin, text, reply_mode, opts| {
            build_thread_message(BuildThreadMessageInput {
                from_session_id: Some(&session_id),
                from_project: from_project.as_deref(),
                reply_mode: Some(reply_mode),
                sender_reachable: opts.sender_reachable.filter(|reachable| !reachable),
                ..BuildThreadMessageInput::new(origin, &title, text)
            })
        }),
        caused_by: None,
    };
    if scope.causes_turn_in.is_empty() {
        return Ok(turn);
    }
    let new_id = deps.new_id.as_ref().map_or_else(rt::crypto::random_uuid, |new_id| new_id());
    let caused_by = caused_by_for(&caller.thread_id, caller.exchange.as_ref(), &new_id);
    assert_exchange_room(&caused_by)?;
    for target in scope.causes_turn_in.iter().collect::<IndexSet<_>>() {
        if target == NEW_SESSION {
            continue;
        }
        if *target == caller.thread_id {
            return Err(permission_denied(format!("{} cannot cause a turn in this chat itself.", tool.name)));
        }
        let head = read_thread_head(api, target, &ThreadHeadQuery::default()).await?.head;
        assert_target_mode_not_broader(&caller.into(), target, head.runtime_mode.as_str())?;
    }
    turn.caused_by = Some(caused_by);
    Ok(turn)
}
