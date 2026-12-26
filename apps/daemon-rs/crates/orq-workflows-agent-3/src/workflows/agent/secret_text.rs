//! Port of apps/daemon/src/workflows/agent/secret-text.ts
//!
//! Keeping secret values out of the agent block's persisted state (spec §5.7, §5.8).
//!
//! An agent block's prompt may carry `{{ secrets.X }}`, and the block persists what it is about to send (its template, its prompt, the pending
//! input, the command body) in its `WaitingOn` BEFORE the POST, so a restart re-sends the same text, and `WaitingOn` lands in `run.json`
//! unredacted. So the block never keeps a secret's value in that state: every occurrence of a secret value (the engine redactor's own matching:
//! ≥ 4 characters, longest value first, one pass) is replaced by a marker naming the secret, `\u{E000}<NAME>\u{E001}` (Unicode private-use code
//! points, which no prompt, git status or `{variable}` produces), and the value is put back only in the body actually POSTed. A resumed
//! `creating` / `sending` therefore re-sends the real values, read from the run's secrets at that moment. A marker naming a secret that no longer
//! exists is sent as nothing.
//!
//! Unlike `«secret:NAME»`, the marker is reversible without ambiguity: a prompt can quote the redactor's placeholder text, but not a private-use
//! pair.
use indexmap::IndexMap;

/// Every secret value replaced by its marker; already-protected state stays protected.
pub fn protect_secrets(text: &str, secrets: &IndexMap<String, String>) -> String {
    todo!()
}

/// Every marker replaced by its secret's value (only for what is sent, never for what is kept).
pub fn reveal_secrets(text: &str, secrets: &IndexMap<String, String>) -> String {
    todo!()
}
