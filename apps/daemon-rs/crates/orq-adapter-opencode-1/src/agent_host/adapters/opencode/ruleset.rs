//! Port of apps/daemon/src/agent-host/adapters/opencode/ruleset.ts
//!
//! Agent host: OpenCode permission rules and decision mapping (spec §4.3 and §4.4, the OpenCode column).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/opencodeRuntime.ts` (`buildOpenCodePermissionRules`,
//! `toOpenCodePermissionReply`) and `apps/server/src/provider/Layers/OpenCodeAdapter.ts` (the request-type and decision maps).
use orq_adapter_codex_3::agent_host::adapters::opencode::protocol::{OpenCodePermissionReply, OpenCodePermissionRequest};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ApprovalDecision, ApprovalOption, CanonicalRequestType, RuntimeMode};
use rt::str16;
use serde::{Deserialize, Serialize};

rt::string_enum! {
    /// What an [`OpenCodePermissionRule`] does with a match.
    pub enum OpenCodePermissionAction { Allow = "allow", Ask = "ask", Deny = "deny" }
}

/// One rule. The LAST one that matches decides.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenCodePermissionRule {
    pub permission: String,
    pub pattern: String,
    pub action: OpenCodePermissionAction,
}

impl OpenCodePermissionRule {
    /// `{ permission, pattern, action }`.
    pub fn new(permission: impl Into<String>, pattern: impl Into<String>, action: OpenCodePermissionAction) -> Self {
        Self { permission: permission.into(), pattern: pattern.into(), action }
    }
}

/// A session's rules, in order.
pub type OpenCodePermissionRuleset = Vec<OpenCodePermissionRule>;

/// §4.4's OpenCode column, as a rule **list**: OpenCode has no `edit`/`bash`/`webfetch` map.
///
/// `Auto` keeps asking by deliberate choice, not by omission: the documented rule is that providers without an AI reviewer fall back to
/// Supervised. `edit` is `allow` **only** for `AutoAcceptEdits`.
pub fn build_open_code_permission_rules(runtime_mode: RuntimeMode) -> OpenCodePermissionRuleset {
    use OpenCodePermissionAction::{Allow, Ask};
    let edit = if runtime_mode == RuntimeMode::AutoAcceptEdits { Allow } else { Ask };
    let rules: &[(&str, &str, OpenCodePermissionAction)] = if runtime_mode == RuntimeMode::FullAccess {
        &[("*", "*", Allow), ("external_directory", "*", Allow)]
    } else {
        &[
            ("*", "*", Ask),
            ("read", "*", Allow),
            ("read", "*.env", Ask),
            ("read", "*.env.*", Ask),
            ("read", "*.env.example", Allow),
            ("glob", "*", Allow),
            ("grep", "*", Allow),
            ("lsp", "*", Allow),
            ("skill", "*", Allow),
            ("todowrite", "*", Allow),
            ("bash", "*", Ask),
            ("edit", "*", edit),
            ("webfetch", "*", Ask),
            ("websearch", "*", Ask),
            ("codesearch", "*", Ask),
            ("external_directory", "*", Ask),
            ("doom_loop", "*", Ask),
            ("question", "*", Allow),
        ]
    };
    rules.iter().map(|(permission, pattern, action)| OpenCodePermissionRule::new(*permission, *pattern, *action)).collect()
}

/// §4.3's OpenCode column. `AcceptForSession` and `AcceptAlways` both reply `always`, which OpenCode persists **per directory, across
/// every session on this server**: that is why the option label says "workspace" and carries a warning, and why a full-access
/// auto-answer is never `always`.
pub fn to_open_code_permission_reply(decision: ApprovalDecision) -> OpenCodePermissionReply {
    match decision {
        ApprovalDecision::Accept => OpenCodePermissionReply::Once,
        ApprovalDecision::AcceptForSession | ApprovalDecision::AcceptAlways => OpenCodePermissionReply::Always,
        ApprovalDecision::Decline | ApprovalDecision::Cancel | ApprovalDecision::Unknown(_) => OpenCodePermissionReply::Reject,
    }
}

/// The inverse, for a `permission.replied` frame the user did not raise here.
pub fn from_open_code_permission_reply(reply: &OpenCodePermissionReply) -> ApprovalDecision {
    match reply {
        OpenCodePermissionReply::Once => ApprovalDecision::Accept,
        OpenCodePermissionReply::Always => ApprovalDecision::AcceptForSession,
        OpenCodePermissionReply::Reject | OpenCodePermissionReply::Other(_) => ApprovalDecision::Decline,
    }
}

/// Every OpenCode permission needs an actionable approval card.
pub fn map_permission_to_request_type(permission: &str) -> CanonicalRequestType {
    match permission {
        "read" => CanonicalRequestType::FileReadApproval,
        "edit" => CanonicalRequestType::FileChangeApproval,
        _ => CanonicalRequestType::CommandExecutionApproval,
    }
}

/// The card's buttons. OpenCode advertises **no** options array of its own (fixtures README observation 9), so the adapter supplies
/// §4.3's set, with the workspace warning naming the pattern an `always` would actually widen (`echo *`, not `echo hi`), which
/// `permission.asked.always` carries.
pub fn approval_options_for(request: &OpenCodePermissionRequest) -> Vec<ApprovalOption> {
    let always = request.always.as_deref().unwrap_or_default();
    let widened: Vec<&str> = always.iter().map(String::as_str).filter(|pattern| !str16::trim(pattern).is_empty()).collect();
    let warning = if widened.is_empty() {
        "Applies to matching requests in other OpenCode sessions in this workspace.".to_owned()
    } else {
        format!("Applies to {} in every OpenCode session in this workspace.", widened.join(", "))
    };
    let option = |decision, label: &str, warning| ApprovalOption { decision, label: label.to_owned(), warning, origin: rt::Origin::new() };
    vec![
        option(ApprovalDecision::Accept, "Allow once", None),
        option(ApprovalDecision::AcceptForSession, "Allow for workspace", Some(warning)),
        option(ApprovalDecision::Decline, "Deny", None),
        option(ApprovalDecision::Cancel, "Cancel", None),
    ]
}

/// What the approval card shows under the title.
pub fn permission_detail(request: &OpenCodePermissionRequest) -> String {
    let patterns: Vec<&str> = request.patterns.iter().map(String::as_str).filter(|pattern| *pattern != "*").collect();
    if request.permission == "bash" && !patterns.is_empty() {
        return patterns.join("\n");
    }
    let permission = request.permission.replace('_', " ");
    [&[permission.as_str()], patterns.as_slice()].concat().join("\n")
}
