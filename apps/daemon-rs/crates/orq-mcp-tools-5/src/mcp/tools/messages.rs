//! Port of apps/daemon/src/mcp/tools/messages.ts
//!
//! Catalog family module `messages` (Conversation: `create_session`, `send_message`; unified MCP design 2026-10-15 §4 rows 10 and 13,
//! §8).
//!
//! The agent-to-agent conversation: `create_session` opens a chat (for a chat caller as its `opened` child or its `delegate` task,
//! `agent_created`, §13 c) and `send_message` talks to one, each with a reply mode: `wait` returns the final reply of the turn that
//! accepts the message, `notify` (chat only) delivers it later as a new message, `none` is fire and forget. Reply-requesting messages
//! go through the reply-subscription routes (socket-only): persisted before posting and bound to the turn that accepts them.
//!
//! The steer-and-await path (`dispatch_turn` with `wait`, `await_turn`) serves an old agent host's `thread_send {wait}` alias (spec
//! §14.1); `reply: "none"` is `dispatch_turn` without the wait.
use orq_api_5::api_pkg::AgentConversationHome;
use orq_api_agent_chat_13::api_pkg::agent_chat::{MAX_TURN_INPUT_CHARS, THREAD_MESSAGE_OVERHEAD_CHARS};
use orq_mcp_3::mcp::agents::AgentView;
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use rt::Result;
use serde::{Deserialize, Serialize};
use std::rc::Rc;

/// How long a needs-input the snapshot contradicts waits for the summary to move before looking again anyway: just past one host poll
/// (`SUMMARY_POLL_INTERVAL_MS`, 1.5 s, `agent_chat/summary.rs`). The session's next bus event normally ends the wait first.
const STALE_RECHECK_MS: i64 = 2_000;
/// How long send_message waits for the answer to a `/goal` the host runs itself (goals §5.1), counted from when the session is up (the
/// host starts one first when there is none: after stop_session, a host restart, an account switch) and never past the call's timeout:
/// Codex's own deadline for the command (`CODEX_GOAL_COMMAND_MS`, 10 s) with room to spare. A command that changes nothing (a pause of
/// a paused goal) writes no row.
const GOAL_ANSWER_WAIT_MS: i64 = 15_000;
/// Once a goal update has landed, how long the rest of the same command gets: replacing a goal writes "cleared", then "set". Also the
/// whole window of a command the goal already makes a no-op (`goal_command_changes_nothing`).
const GOAL_ANSWER_SETTLE_MS: i64 = 500;
/// How soon the thread is read again when nothing about the session moved: a status answer moves no summary field.
const GOAL_ANSWER_RECHECK_MS: i64 = 1_000;
/// The most an answer takes, in UTF-8 bytes of its JSON: a status quotes an objective of up to 4 000 characters.
const GOAL_ANSWER_BYTES: i64 = 8_192;
const GOAL_NO_ANSWER_HINT: &str = "No answer came: the command changed nothing (the goal was already so), or the host is still on it. session.chat.goal is the goal as it stands; read_transcript shows an answer that lands later.";

const MAX_REPLY_WAIT_SECONDS: i64 = 600;
const DEFAULT_REPLY_WAIT_SECONDS: i64 = 120;
/// The most unfinished children a chat's tools may have made (§5.6: every relation, agent-created only, §13 c).
pub const MAX_OPEN_CHILDREN: usize = 6;
/// Agent depth (§5.6, D-15): agent-created delegate and opened links, a top-level chat's child being 1.
pub const MAX_AGENT_DEPTH: i64 = 2;
/// How long a child with no turn on its summary yet counts as unfinished (its first turn shows within a host poll).
const NEW_CHILD_GRACE_MS: i64 = 60_000;
/// A chat caller's text, room left for the provenance header (§8.2). UTF-16 units.
const CHAT_TEXT_MAX_CHARS: usize = MAX_TURN_INPUT_CHARS - THREAD_MESSAGE_OVERHEAD_CHARS;
/// A reply's ceiling in a result, in UTF-8 bytes of its JSON.
const REPLY_RESULT_MAX_BYTES: i64 = 40_000;

// --- send_message (§4 row 13, §8.1) ---

fn build_send_message() -> AnyOrquesterTool {
    todo!()
}

// --- create_session (§4 row 10, §4.1) ---

rt::string_enum! {
    /// Where a launch's account came from (D-24).
    pub enum AccountSource { Requested = "requested", Inherited = "inherited", FamilyDefault = "family-default" }
}

/// The conversation a resume names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumeRow {
    pub id: String,
    /// The agent's registry ref id.
    pub agent: String,
    pub title: String,
    pub home: AgentConversationHome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// What [`launch_model`] picked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchModel {
    pub slug: String,
    pub is_legacy: bool,
}

/// What [`launch_account`] picked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchAccount {
    /// Absent: the launch names none (the family default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub source: AccountSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// The model a launch gets (D-23, `resolve_launch_model`, the one function `list_agents` reports its default with): the named one
/// (legacy accepted and marked), else the inherited one while the catalogue still lists it, else the catalogue default (never a legacy
/// model). Fails on an unknown `requested` model, and while the catalogue is still loading. `agent` comes from `load_agents` with
/// `include_legacy_models`.
pub fn launch_model(agent: &AgentView, requested: Option<&str>, inherited: Option<&str>) -> Result<LaunchModel> {
    todo!()
}

/// The account a launch names and where it came from (D-24): requested, this chat's (same agent), or the family default. A transcript in
/// a managed account's home is visible only from there, so `resume` forces that account. Fails only on a `requested` account the agent
/// does not have.
pub fn launch_account(agent: &AgentView, requested: Option<&str>, inherited: Option<&str>, resume: Option<&ResumeRow>) -> Result<LaunchAccount> {
    todo!()
}

/// The daemon's refusals of a launch's Agent Profile (`SessionProfileError` codes through the create route).
const PROFILE_REFUSALS: &[&str] = &["PROFILE_NOT_FOUND", "PROFILE_NOT_READY", "PROFILE_UNSUPPORTED_AGENT"];

/// Failures after which the create may still have happened (the daemon or the service behind it failed mid-request): the agent is told
/// to look before retrying, at the moment it decides (agents retried at once while the rule lived only in the instruction block).
const CREATE_OUTCOME_UNKNOWN: &[&str] = &["HOST_UNAVAILABLE", "INTERNAL"];
/// Appended to a [`CREATE_OUTCOME_UNKNOWN`] failure's message.
pub const CREATE_OUTCOME_UNKNOWN_HINT: &str = "The chat may have been opened anyway: check list_sessions before retrying.";

fn build_create_session() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static SEND_MESSAGE: AnyOrquesterTool = build_send_message();
    static CREATE_SESSION: AnyOrquesterTool = build_create_session();
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([create_session_tool(), send_message_tool()]);
}

/// `send_message`: every call returns the same tool, the one in [`messages_family`].
pub fn send_message_tool() -> AnyOrquesterTool {
    SEND_MESSAGE.with(Rc::clone)
}

/// `create_session`: every call returns the same tool, the one in [`messages_family`].
pub fn create_session_tool() -> AnyOrquesterTool {
    CREATE_SESSION.with(Rc::clone)
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools. `read_transcript` is the sessions family's
/// (`sessions.rs`).
pub fn messages_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
