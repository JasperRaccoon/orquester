//! Port of apps/daemon/src/agent-host/adapters/claude/decisions.ts
//!
//! Claude adapter: approval decisions (spec §4.3, Claude's column).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeAdapter.ts:312-331` (`toSessionPermissionUpdates`) and `:4802-4823` (the
//! decision mapping).
//!
//! | Decision | Claude |
//! |---|---|
//! | `accept` | `{behavior:"allow", updatedInput}` |
//! | `acceptForSession` | allow **+** `updatedPermissions` rescoped to `destination:"session"` |
//! | `acceptAlways` | **deny**: Claude has no permanent grant through `canUseTool` |
//! | `decline` | `{behavior:"deny", message:"User declined tool execution."}` |
//! | `cancel` | `{behavior:"deny", message:"User cancelled tool execution."}` |
//!
//! A decline that redirects (the user sent a message over the card) denies with `APPROVAL_REDIRECT_MESSAGE`, so Claude reads the message that
//! follows as the new instruction rather than retrying the tool. A subagent's request is denied with the user's own words instead
//! (`feedback`): the message is not steered into the main agent, so the denial is the only way it reaches the agent that asked (T3
//! `b7e802bd`).
use claude_sdk::{CanUseToolOptions, PermissionResult, PermissionUpdate};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, ApprovalOption};
use serde_json::Value;

const DECLINE_MESSAGE: &str = "User declined tool execution.";
const CANCEL_MESSAGE: &str = "User cancelled tool execution.";
/// `acceptAlways` has no expression through `canUseTool`. Denying with a plain message would read to the model as a refusal of the work; this
/// says what actually happened so it can offer the session-scoped option instead.
const ACCEPT_ALWAYS_UNSUPPORTED_MESSAGE: &str =
    "Claude Code cannot grant a permanent permission from here. Use \"Always allow this session\" instead.";

/// [`permission_result_for_decision`]'s argument.
#[derive(Clone, Copy, Debug)]
pub struct PermissionResultForDecisionInput<'a> {
    pub decision: ApprovalDecision,
    pub tool_name: &'a str,
    pub tool_input: &'a Value,
    pub suggestions: Option<&'a [PermissionUpdate]>,
    /// The decline redirects: the user's message follows it as a steer.
    pub redirect: bool,
    /// The user's own words for the agent that asked (a subagent's request): the denial itself.
    pub feedback: Option<&'a str>,
}

impl<'a> PermissionResultForDecisionInput<'a> {
    /// The required fields; no suggestion, no redirect, no feedback.
    pub fn new(decision: ApprovalDecision, tool_name: &'a str, tool_input: &'a Value) -> Self {
        Self { decision, tool_name, tool_input, suggestions: None, redirect: false, feedback: None }
    }
}

/// What the SDK is answered for a decision.
pub fn permission_result_for_decision(input: PermissionResultForDecisionInput<'_>) -> PermissionResult {
    todo!()
}

/// What [`claude_approval_presentation`] adds to the card.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClaudeApprovalPresentation {
    pub reason: Option<String>,
    pub options: Option<Vec<ApprovalOption>>,
}

/// What the card says beside the request itself: why Claude asked (`decision_reason`: an ask rule, a path outside the workspace, a safety
/// check), and the options when the CLI forbids a standing grant (`suppress_always_allow_rule`). The reason is dropped when it only repeats
/// the card's detail, and is absent when Claude gives none.
// Adapted from T3 Code (MIT): apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts
pub fn claude_approval_presentation(detail: &str, callback_options: &CanUseToolOptions) -> ClaudeApprovalPresentation {
    todo!()
}
