//! Port of apps/daemon/src/agent-host/session-tools/mention-hint.ts
//!
//! The hint a user turn gets when it refers to another chat ("in another session…", "that chat said…"): Orquester can read it.
//! Without it, agents treated a quote from another chat as all there was, even with `search_sessions` fully described in their tool
//! list (tool-use eval `other-chat-read-through-session-tools`: 0 of 18 samples without the hint, 4 of 4 with it on the turn).
//!
//! Pure: an adapter attaches the hint through a channel that is not the user's text, so nothing is stripped from history. Claude: a
//! `UserPromptSubmit` hook's `additionalContext`; Codex: its own `turn/start` `additionalContext` entry; OpenCode: the turn's
//! `system`. Grok takes rules only when a session starts, so it gets none.

pub const SESSION_MENTION_HINT: &str = "The user refers to another chat. Orquester can read it: find it with search_sessions (a phrase from it), then read its recent turns with read_transcript, since a quote or snippet leaves its context out.";

/// The hint for a user turn's text, or `None` when it names no other chat. A message from another chat (`[Sent by …]`,
/// `[Reply from …]`, …: `parse_thread_message`) already names its chat and session: no hint.
pub fn session_mention_hint(text: &str) -> Option<&'static str> {
    todo!()
}
