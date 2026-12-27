//! Port of packages/api/src/agent-chat/prompts.ts
//!
//! The user's own prompts in a thread: what the right rail's History lists and lets the user reuse. One rule for the
//! host's `GET …/prompts` and the client's fallback over the retained window.

use super::plan::PLAN_IMPLEMENTATION_PROMPT_PREFIX;
use rt::str16;

/// A `user` row the provider's own transcript wrote and nobody typed: the Claude CLI records a slash command as
/// `<command-name>…`, its output as `<local-command-stdout>…`, a subagent's completion as `<task-notification>…`, and a
/// few notices as `<system-reminder>…` / `<local-command-caveat>…`. A resumed history projects them as user messages.
pub const PROVIDER_INTERNAL_USER_PREFIXES: [&str; 5] =
    ["<command-name>", "<local-command-stdout>", "<local-command-caveat>", "<task-notification>", "<system-reminder>"];

/// Whether a `user` message's text is one of [`PROVIDER_INTERNAL_USER_PREFIXES`]' rows.
pub fn is_provider_internal_user_text(text: &str) -> bool {
    let start = str16::trim_start(text);
    PROVIDER_INTERNAL_USER_PREFIXES.iter().any(|prefix| start.starts_with(prefix))
}

/// A sent `user` message's text as a prompt the user can reuse, or `None` when it is not one they typed: a
/// provider-internal row, the verbatim `/compact` (rendered as a compaction marker, never a bubble), the plan's
/// Implement prompt (the app composed it), or nothing but image placeholders.
///
/// Reuse is text-only, so every `[Image #N]` placeholder goes, with the space before it ("a [Image #1] b" → "a b").
pub fn recallable_prompt_text(text: &str) -> Option<String> {
    if is_provider_internal_user_text(text) {
        return None;
    }
    let trimmed = str16::trim(text);
    // Length first: a pasted log must not be lowercased whole to learn it is not "/compact".
    if str16::len(trimmed) == "/compact".len() && trimmed.to_lowercase() == "/compact" {
        return None;
    }
    if trimmed.starts_with(str16::trim_end(PLAN_IMPLEMENTATION_PROMPT_PREFIX)) {
        return None;
    }
    // The composer's `[Image #N]` placeholder, with one space before it.
    let without_images = rt::re!(r"[ \t]?\[Image #\d+\]", "g").replace(trimmed, "");
    let without_images = str16::trim(&without_images);
    (!without_images.is_empty()).then(|| without_images.to_owned())
}

#[cfg(test)]
#[path = "prompts_test.rs"]
mod prompts_test;
