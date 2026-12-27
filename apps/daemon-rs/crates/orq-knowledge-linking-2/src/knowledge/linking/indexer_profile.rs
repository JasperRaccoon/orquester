//! Port of apps/daemon/src/knowledge/linking/indexer-profile.ts
//!
//! Knowledge Graph linking: the managed, hidden "Knowledge indexer" Agent Profile every worker chat launches with (spec "Indexing on the
//! subscription"), and the worker's first message.
//!
//! The profile has no items (no skills, no MCP servers beyond Orquester's own, no hooks, no commands, no plugins), hides the built-in skills of every
//! agent, turns the Workflow tool off and (Claude only, `claudeBuiltinTools: false`) starts Claude Code with NO built-in tools (SDK `tools: []`): the
//! chat can only call MCP tools, of which it needs the two worker tools. Its short instruction text is the worker protocol; it rides the system prompt,
//! so it is prompt-cached and paid once per chat. A profile chat also drops the account's user CLAUDE.md, and the chat's cwd is the plugin's empty
//! workers dir, so no project instructions load either.
//!
//! [`ensure_knowledge_indexer_profile`] is idempotent (`SessionProfileService::ensure_managed`): call it when the plugin is enabled and before each run;
//! an unchanged profile is not rewritten.
use async_trait::async_trait;
use orq_config_3::config_pkg::SessionProfileSettingsRecord;
use orq_session_profiles_1::session_profiles::store::ManagedProfileSpec;
use orq_session_profiles_3::session_profiles::service::{EnsuredManagedRevision, SessionProfileService};
use rt::Result;
use serde_json::json;
use std::sync::LazyLock;

pub const KNOWLEDGE_INDEXER_PROFILE_ID: &str = "orquester-knowledge-indexer";
pub const KNOWLEDGE_INDEXER_MANAGED: &str = "knowledge-indexer";

macro_rules! next_tool {
    () => {
        "knowledge_worker_next_task"
    };
}
macro_rules! submit_tool {
    () => {
        "knowledge_worker_submit"
    };
}
pub const KNOWLEDGE_WORKER_NEXT_TOOL: &str = next_tool!();
pub const KNOWLEDGE_WORKER_SUBMIT_TOOL: &str = submit_tool!();

const KNOWLEDGE_INDEXER_INSTRUCTIONS: &str = concat!(
    r#"You are a Knowledge Graph indexing worker. You answer extraction tasks, one after another, and nothing else.

Protocol:
1. Call "#,
    next_tool!(),
    r#".
2. When it returns a task, do exactly what the task's instructions say to its input. When "instructions" is null, the instructions are the ones you received with the task named in "sameInstructionsAs".
   A long task comes in parts ("This task is in N parts. Part 1 of N"): call "#,
    next_tool!(),
    r#" with {"taskId": "<its id>", "part": 2}, then part 3, and so on until you have all N parts. The parts follow on from each other; only then answer the whole task, once.
3. Call "#,
    submit_tool!(),
    r#" with the taskId and, as the answer, ONLY the JSON the instructions ask for: no prose, no explanation, no code fence.
4. The submit result carries your next task: go back to step 2. If the answer is refused, fix it and submit the same task again.
5. When you are told "done", stop and end your turn with one short line.

Never use any other tool, never read or write files, never ask questions, and never add commentary between tasks."#
);

/// The worker chat's one user message: the protocol itself is in the profile's instructions.
pub const KNOWLEDGE_WORKER_PROMPT: &str = concat!("Start: call ", next_tool!(), r#" and work through the tasks until you are told "done"."#);

pub static KNOWLEDGE_INDEXER_PROFILE: LazyLock<ManagedProfileSpec> = LazyLock::new(|| ManagedProfileSpec {
    id: KNOWLEDGE_INDEXER_PROFILE_ID.into(),
    managed: KNOWLEDGE_INDEXER_MANAGED.into(),
    name: "Knowledge indexer".into(),
    description: "Orquester's Knowledge Graph indexing chats (managed; not editable).".into(),
    settings: SessionProfileSettingsRecord {
        hide_builtin_skills: Some(json!({ "claude": true, "codex": true, "grok": true, "opencode": true })),
        claude_workflow_tool: Some(false.into()),
        claude_builtin_tools: Some(false.into()),
        ..Default::default()
    },
    instructions: KNOWLEDGE_INDEXER_INSTRUCTIONS.into(),
});

/// What [`ensure_knowledge_indexer_profile`] needs of the profile service.
#[async_trait(?Send)]
pub trait ManagedProfiles {
    async fn ensure_managed(&self, spec: &ManagedProfileSpec) -> Result<EnsuredManagedRevision>;
}
#[async_trait(?Send)]
impl ManagedProfiles for SessionProfileService {
    async fn ensure_managed(&self, spec: &ManagedProfileSpec) -> Result<EnsuredManagedRevision> {
        SessionProfileService::ensure_managed(self, spec).await
    }
}

/// Creates or re-aligns the managed profile; answers its id.
pub async fn ensure_knowledge_indexer_profile(profiles: &dyn ManagedProfiles) -> Result<String> {
    Ok(profiles.ensure_managed(&KNOWLEDGE_INDEXER_PROFILE).await?.profile_id)
}

#[cfg(test)]
#[path = "indexer_profile_test.rs"]
mod indexer_profile_test;
