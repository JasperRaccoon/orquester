//! Port of apps/daemon/src/agent-host/adapters/codex/modes.ts
//!
//! Codex adapter: permission modes and launch configuration (spec §4.4).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/CodexSessionRuntime.ts:509-666`.
//!
//! Codex expresses the permission mode on **three** axes, and the turn-level sandbox uses a different spelling from the thread-level one
//! (`readOnly`/`workspaceWrite`/`dangerFullAccess` vs `read-only`/`workspace-write`/`danger-full-access`). Both spellings are here so no
//! caller has to remember which is which.
//!
//! `approvalsReviewer` is **always sent explicitly**, including on resume: omitting it keeps the thread's previous reviewer and leaves
//! `auto_review` sticky after a mode switch (§4.4).
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::{ApprovalsReviewer, AskForApproval, SandboxMode, SandboxPolicy};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::{CollaborationMode, ModeKind, Settings};
use orq_api_agent_chat_13::api_pkg::agent_chat::{InteractionMode, RuntimeMode};
use serde::Serialize;

/// What a permission mode sets on a thread (TS's private `CodexThreadConfig`; that name is `session_tools.rs`'s here).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexThreadModeConfig {
    pub approval_policy: AskForApproval,
    pub sandbox: SandboxMode,
    pub approvals_reviewer: ApprovalsReviewer,
}

/// §4.4, the Codex column.
pub fn runtime_mode_to_thread_config(mode: RuntimeMode) -> CodexThreadModeConfig {
    let (approval_policy, sandbox, approvals_reviewer) = match mode {
        RuntimeMode::ApprovalRequired | RuntimeMode::Other(_) => (AskForApproval::Untrusted, SandboxMode::ReadOnly, ApprovalsReviewer::User),
        RuntimeMode::AutoAcceptEdits => (AskForApproval::OnRequest, SandboxMode::WorkspaceWrite, ApprovalsReviewer::User),
        RuntimeMode::Auto => (AskForApproval::OnRequest, SandboxMode::WorkspaceWrite, ApprovalsReviewer::AutoReview),
        RuntimeMode::FullAccess => (AskForApproval::Never, SandboxMode::DangerFullAccess, ApprovalsReviewer::User),
    };
    CodexThreadModeConfig { approval_policy, sandbox, approvals_reviewer }
}

/// The per-turn sandbox policy, whose spelling differs from the thread one (§4.4).
///
/// `networkAccess` is false everywhere but full access, matching what `thread/start` resolves to on this CLI (`sandbox: {type:"readOnly",
/// networkAccess:false}` in every capture). `writableRoots` stays empty so the server keeps the thread's own runtime workspace roots rather
/// than having them replaced per turn.
pub fn runtime_mode_to_turn_sandbox_policy(mode: RuntimeMode) -> SandboxPolicy {
    match mode {
        RuntimeMode::ApprovalRequired | RuntimeMode::Other(_) => SandboxPolicy::ReadOnly { network_access: false },
        RuntimeMode::AutoAcceptEdits | RuntimeMode::Auto => SandboxPolicy::WorkspaceWrite {
            writable_roots: Vec::new(),
            network_access: false,
            exclude_tmpdir_env_var: false,
            exclude_slash_tmp: false,
        },
        RuntimeMode::FullAccess => SandboxPolicy::DangerFullAccess,
    }
}

/// Normalise a skill mention to the `$name` Codex parses natively (§4.6.8).
///
/// Invocation is `$name` on the wire for every provider and the adapter translates. For Codex that is only this: the composer's skill trigger
/// is `\p{Sc}` (ANY currency symbol), because a `€`, `£` or `¥` key is where `$` sits on a non-US layout, and the CLI understands `$` alone. A
/// currency AMOUNT (`€50`, `$1.5k`) is left as prose, and an unknown `$foo` stays literal: the CLI decides, not us (§4.6.5 c).
///
/// *Ported from T3 Code (MIT): `CodexSessionRuntime.ts:608-610`.*
pub fn normalise_skill_mentions(text: &str) -> String {
    rt::re!(
        r"(^|\s)\p{Sc}(?![0-9][0-9_]*(?:[kKmMbBtT]|[eE][0-9]+)?(?:\s|$))(?=[a-zA-Z0-9:_-]*[a-zA-Z])([a-zA-Z0-9][a-zA-Z0-9:_-]*)(?=\s|$)",
        "gu"
    )
    .replace(text, "$1$$$2")
}

/// Plan mode on Codex 0.154.0 is **sticky thread state**, not a per-turn flag (fixtures README observation 9): sending `collaborationMode` on
/// turn A and omitting it on turn B leaves the thread in plan mode forever. So the value is sent on **every** turn, `{mode:"default"}` included.
///
/// `developer_instructions: null` means "use the built-in instructions for the selected mode". T3 builds and sends its own ~9 KB prompt; on
/// this CLI that would *replace* a maintained upstream one, so we send `null`.
pub fn interaction_mode_to_collaboration_mode(interaction_mode: InteractionMode, model: &str, effort: Option<&str>) -> CollaborationMode {
    CollaborationMode {
        mode: if interaction_mode == InteractionMode::Plan { ModeKind::Plan } else { ModeKind::Default },
        settings: Settings { model: model.to_owned(), reasoning_effort: effort.map(str::to_owned), developer_instructions: None },
    }
}

#[cfg(test)]
#[path = "mapping_test.rs"]
mod mapping_test;
