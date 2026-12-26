//! Port of apps/daemon/src/agent-host/orchestration/slash.ts
//!
//! Agent host: host-native slash commands (spec §4.6.5(b), §4.6.9).
//!
//! Ported from T3 Code (MIT): `apps/server/src/orchestration/Layers/ProviderCommandReactor.ts:95-98` (the exact `/compact` predicate) and
//! `packages/shared/src/model.ts:412-431` (`applyClaudePromptEffortPrefix`'s guard, with the comment "Prefixing a slash command turns it into
//! plain prose, so Claude never runs it").
//!
//! Two commands are host-native:
//!
//! - **`/compact`, on every adapter.** The rule is deliberately narrow: role `user`, **no attachments**, and the trimmed lowercased text is
//!   exactly `/compact`.
//! - **`/goal …`, on an adapter whose `capabilities.goals.command` is `host`** (Codex, whose app-server takes goals as `thread/goal/*` requests
//!   and would otherwise read `/goal clear` as a prompt; T3 #13252; goals §5.1). It is parsed by [`parse_host_goal_command`], never forwarded,
//!   and a malformed one is refused before anything is committed. On every other adapter `/goal …` is an ordinary command, and its CLI parses it.
//!
//! Everything else is forwarded as the turn text, as typed: the host does not validate the name against the catalog and does not rewrite it. The
//! CLI decides, with one refusal, Grok's `/always-approve` ([`blocked_provider_command_message`]).
use orq_agent_host_boxes_1::agent_host::adapter::HostGoalCommand;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, AttachmentRef};

/// The literal a compaction turn is persisted as (§4.6.5(b)).
pub const COMPACT_COMMAND_TEXT: &str = "/compact";

/// `/compact` and nothing else; no attachments is an empty slice. A `/turn` matching this and the `/compact` command of §6.2 land on exactly the
/// same host path, refusal and queueing rules included.
pub fn is_host_native_compact(text: &str, attachments: &[AttachmentRef]) -> bool {
    todo!()
}

/// The longest goal objective, in characters (goals §5.1). Codex's own bound (`MAX_THREAD_GOAL_OBJECTIVE_CHARS`), counted the way Codex counts it
/// (`chars().count()`: code points, not UTF-16 units), so the host never refuses an objective the provider would take, nor forwards one it refuses.
const MAX_GOAL_OBJECTIVE_CHARS: usize = 4_000;

const GOAL_OBJECTIVE_TOO_LONG_MESSAGE: &str = "A goal is limited to 4000 characters.";

/// A host-parsed `/goal …` (goals §5.1): the command, `Some(Err(message))` for a goal command the host refuses, or `None` for text that is not a
/// goal command at all. Only ever consulted for an adapter whose goals are the host's (`capabilities.goals.command` is `host`).
///
/// Codex's TUI grammar, `/goal [<objective>|clear|edit|pause|resume]`: the trimmed text must be `/goal` followed by whitespace or nothing (so
/// `/goals` is not one); the rest, trimmed, is the argument. `""` or `status` asks for the status; `pause`, `resume` and `clear` match the WHOLE
/// argument, case-insensitively (`/goal pause the deploy` is an objective); `edit <objective>` rewrites the objective; anything else sets a goal.
/// An objective is 1 to 4000 code points after trimming.
///
/// The errors are refused on `decide("turn")`, before anything is committed, the same rule as [`blocked_provider_command_message`] (R2 #7): a
/// refusal after the user's bubble is on disk cannot be taken back.
pub fn parse_host_goal_command(text: &str, attachments: &[AttachmentRef]) -> Option<Result<HostGoalCommand, String>> {
    todo!()
}

/// The refusal message for a provider command the host blocks, or `None`.
///
/// §4.6.5(c)/§4.6.6: Grok's `/always-approve` is the only one: a provider-side permission change would desynchronise the host's runtime mode, and
/// on that CLI it is additionally a no-op.
///
/// The refusal belongs HERE, on `decide("turn")`, not only in the adapter: by the time `send_turn` fails, the user message is already committed and
/// the user sees their own `/always-approve` bubble followed by a failure, with no way to take it back (R2 #7). The adapter keeps its own check as
/// the backstop for anything that reaches it another way.
pub fn blocked_provider_command_message(adapter_id: AgentAdapterId, text: &str) -> Option<&'static str> {
    todo!()
}
