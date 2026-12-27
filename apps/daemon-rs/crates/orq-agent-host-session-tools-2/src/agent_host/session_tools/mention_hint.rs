//! Port of apps/daemon/src/agent-host/session-tools/mention-hint.ts
//!
//! The hint a user turn gets when it refers to another chat ("in another session…", "that chat said…"): Orquester can read it.
//! Without it, agents treated a quote from another chat as all there was, even with `search_sessions` fully described in their tool
//! list (tool-use eval `other-chat-read-through-session-tools`: 0 of 18 samples without the hint, 4 of 4 with it on the turn).
//!
//! Pure: an adapter attaches the hint through a channel that is not the user's text, so nothing is stripped from history. Claude: a
//! `UserPromptSubmit` hook's `additionalContext`; Codex: its own `turn/start` `additionalContext` entry; OpenCode: the turn's
//! `system`. Grok takes rules only when a session starts, so it gets none.
use orq_api_agent_chat_13::api_pkg::agent_chat::parse_thread_message;

pub const SESSION_MENTION_HINT: &str = "The user refers to another chat. Orquester can read it: find it with search_sessions (a phrase from it), then read its recent turns with read_transcript, since a quote or snippet leaves its context out.";

/// The hint for a user turn's text, or `None` when it names no other chat. A message from another chat (`[Sent by …]`,
/// `[Reply from …]`, …: `parse_thread_message`) already names its chat and session: no hint.
pub fn session_mention_hint(text: &str) -> Option<&'static str> {
    if parse_thread_message(text).is_some() {
        return None;
    }
    // "another session", "the other chat", "that thread", "my previous conversation", "otra sesión"…
    let mention = rt::re!(
        r"\b(?:an?other|the other|my other|that|previous|earlier|last|older)\s+(?:agent\s+)?(?:chat|session|thread|conversation)s?\b|\b(?:otr[oa]s?|la otra|el otro|esa|ese)\s+(?:sesi[oó]n|chat|conversaci[oó]n|hilo)(?:es|s)?\b",
        "i"
    );
    mention.test(text).then_some(SESSION_MENTION_HINT)
}

#[cfg(test)]
#[path = "mention_hint_test.rs"]
mod mention_hint_test;
