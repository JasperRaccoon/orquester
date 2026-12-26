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
use mcp_sdk::types::CallToolResult;
use orq_api_5::api_pkg::ToolApprovalReference;
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::{AnyOrquesterTool, ApprovalPort, Audience, NowFn, ThreadCaller, ToolCaller};
use orq_session_tools_1::session_tools::contract::SessionSecretRequests;
use rt::abort::AbortSignal;
use rt::{LocalBoxFuture, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;
use zod::{Schema, ZodRawShape};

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
    /// `None`: [`executor_ports`]'s at call time. `Some(None)` (TS `null`): no port, every card is refused.
    pub approvals: Option<Option<Rc<dyn ApprovalPort>>>,
    /// The caller as it is NOW (mode, planning): the gate re-runs on it after a card (§13).
    pub refresh_caller: Option<RefreshCaller>,
    pub secret_requests: Option<Rc<dyn SessionSecretRequests>>,
    /// Default: `rt::time::now_ms`.
    pub now: Option<NowFn>,
    /// Default: a random UUID.
    pub new_id: Option<Rc<dyn Fn() -> String>>,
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
    todo!()
}

/// The strict schema one audience's arguments are parsed with (unknown and stripped keys refused). Built once per tool and audience.
pub fn audience_schema(tool: &AnyOrquesterTool, audience: Audience) -> Schema {
    todo!()
}

/// The description one audience reads: the shared text plus that audience's note.
pub fn audience_description(tool: &AnyOrquesterTool, audience: Audience) -> String {
    todo!()
}

// Helpers

/// SHA-256 (hex) of a value's canonical JSON (sorted keys).
pub fn arguments_hash(value: &Value) -> String {
    todo!()
}

// The executor

/// The result with the call's `toolApproval` reference (§7.1 "After", §7.3): in `structuredContent` (Codex keeps it) and as one more JSON
/// text block (Claude, Grok and OpenCode keep only the text), where the host's slimming finds it (`session_tool_references`). No
/// arguments, no secrets: ids, kind, family, the card's title, the outcome and the user's deny reason.
pub fn with_approval_reference(result: CallToolResult, reference: &ToolApprovalReference) -> CallToolResult {
    todo!()
}

/// Runs one tool call from lookup to result. Never fails: a refusal or an error is a coded `isError` result.
pub async fn execute_tool_call(deps: &ExecutorDeps, call: ToolCall, env: CallEnv) -> CallToolResult {
    todo!()
}
