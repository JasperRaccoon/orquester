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
use orq_agent_host_boxes_1::agent_host::adapter::{APPROVAL_REDIRECT_MESSAGE, approval_feedback_text};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, ApprovalOption};
use rt::str16;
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

/// Permission updates applied for an "Always allow this session" decision.
///
/// The CLI's own suggestions are reused when present but **rescoped to `destination: "session"`**: echoing them verbatim would persist a
/// session-only choice as a permanent rule, because the first suggestion really does target `localSettings`, i.e. `.claude/settings.local.json`
/// (fixtures/claude README observation 11). When the CLI offers no suggestion (the live path for `AskUserQuestion` and `ExitPlanMode`, and
/// common for MCP tools) fall back to a whole-tool session allow rule so the decision still sticks instead of silently degrading into a
/// one-shot accept.
fn to_session_permission_updates(tool_name: &str, suggestions: Option<&[PermissionUpdate]>) -> Vec<PermissionUpdate> {
    let session_scoped: Vec<PermissionUpdate> = suggestions
        .unwrap_or_default()
        .iter()
        .map(|suggestion| PermissionUpdate { destination: "session".to_owned(), ..suggestion.clone() })
        .collect();
    if !session_scoped.is_empty() {
        return session_scoped;
    }
    vec![PermissionUpdate::allow_tool(tool_name, "session")]
}

/// What the SDK is answered for a decision.
pub fn permission_result_for_decision(input: PermissionResultForDecisionInput<'_>) -> PermissionResult {
    let PermissionResultForDecisionInput { decision, tool_name, tool_input, suggestions, .. } = input;
    if decision == ApprovalDecision::Decline {
        // Adapted from T3 Code (MIT): apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts
        if let Some(feedback) = approval_feedback_text(input.feedback) {
            return PermissionResult::deny(feedback);
        }
        if input.redirect {
            return PermissionResult::deny(APPROVAL_REDIRECT_MESSAGE);
        }
    }
    match decision {
        ApprovalDecision::Accept => PermissionResult::allow(tool_input.clone()),
        ApprovalDecision::AcceptForSession => {
            PermissionResult::allow_with(tool_input.clone(), to_session_permission_updates(tool_name, suggestions))
        }
        ApprovalDecision::AcceptAlways => PermissionResult::deny(ACCEPT_ALWAYS_UNSUPPORTED_MESSAGE),
        // Decline and cancel are two answers, not two labels for one: the agent reads a decline as "do it another way" and a cancel as "stop
        // this".
        ApprovalDecision::Cancel => PermissionResult::deny(CANCEL_MESSAGE),
        _ => PermissionResult::deny(DECLINE_MESSAGE),
    }
}

/// "Always allow" would grant more than this ask's own action, so only Approve and Decline.
fn no_standing_grant_options() -> Vec<ApprovalOption> {
    vec![
        ApprovalOption { decision: ApprovalDecision::Decline, label: "Decline".to_owned(), warning: None, origin: rt::Origin::new() },
        ApprovalOption { decision: ApprovalDecision::Accept, label: "Approve".to_owned(), warning: None, origin: rt::Origin::new() },
    ]
}

/// Node's `util.stripVTControlCharacters`.
fn strip_vt_control_characters(text: &str) -> String {
    let ansi = rt::re!(
        r"(?:\u001B\][\s\S]*?(?:\u0007|\u001B\u005C|\u009C))|[\u001B\u009B][[\]()#;?]*(?:\d{1,4}(?:[;:]\d{0,4})*)?[\dA-PR-TZcf-nq-uy=><~]",
        "g"
    );
    ansi.replace(text, "").to_string()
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
    // The reason can carry terminal escapes from the CLI's own prompt renderer.
    let stripped = strip_vt_control_characters(callback_options.decision_reason.as_deref().unwrap_or(""));
    let reason = str16::trim(&stripped);
    ClaudeApprovalPresentation {
        reason: (!reason.is_empty() && reason != str16::trim(detail)).then(|| reason.to_owned()),
        options: (callback_options.suppress_always_allow_rule == Some(true)).then(no_standing_grant_options),
    }
}

#[cfg(test)]
#[path = "launch_test.rs"]
mod launch_test;

#[cfg(test)]
#[path = "decisions_test.rs"]
mod decisions_test;
