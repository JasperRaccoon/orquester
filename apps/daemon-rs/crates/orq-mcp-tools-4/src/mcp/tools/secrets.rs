//! Port of apps/daemon/src/mcp/tools/secrets.ts
//!
//! Catalog family `secrets` (unified MCP design 2026-10-15 §4 row 44, §12.5): `request_secret`, chat-only, in the `core` group.
//! Ported from the session toolkit `session-tools/secrets/` (design 2026-10-14 §5 "Secrets"; adapted from T3 Code, MIT) with
//! behaviour unchanged and the description trimmed to the §9.5 target.
//!
//! Where the value goes:
//! - the daemon keeps the typed value in memory only, in the waiting call (`agent_chat/secret_requests.rs`, reached through
//!   `ctx.secret_requests`), and hands it to THAT call once — no file, no env, no log, no other API response;
//! - the result carries it as `value`, beside a `secretRequest` record (name, purpose, outcome); `secret_result_keys` makes the agent
//!   host remember it for the thread and mask it in everything it persists, and the `secretRequest` shape lets ingestion strip it
//!   structurally too (`@orquester/api` `secret-requests.ts`). The persisted row keeps the record only.
//!
//! What Orquester cannot reach: the provider's own transcript (in the thread's account home) and the model provider's API keep the
//! result as the agent saw it. The description tells the agent to use the value without repeating it.
use orq_api_agent_chat_13::api_pkg::agent_chat::{SECRET_REQUEST_TIMEOUT_MS, SECRET_REQUEST_TOOL_NAME, SecretRequestOutcome};
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;
use std::borrow::Cow;
use std::rc::Rc;

/// "10 minutes": the wait, in the words the agent reads.
fn wait_text() -> String {
    format!("{} minutes", SECRET_REQUEST_TIMEOUT_MS / 60_000)
}

/// What the agent is told once the user answered (or did not).
fn secret_request_note(outcome: SecretRequestOutcome) -> Cow<'static, str> {
    match outcome {
        SecretRequestOutcome::Provided => "The user provided the value. Use it only where it is needed (an env var for one command, the config file the user asked for); never print, echo, log or commit it, and never repeat it in chat.".into(),
        SecretRequestOutcome::Declined => "The user declined; nothing was received. Do not ask again unless the user asks you to; continue without it or explain what is blocked.".into(),
        SecretRequestOutcome::Cancelled => "The request ended before the user answered (the turn was stopped, the session ended, or this call was cancelled); nothing was received.".into(),
        SecretRequestOutcome::TimedOut => format!("No answer within {}: the card was closed and nothing was received. Tell the user what this blocks; call {SECRET_REQUEST_TOOL_NAME} again only if they still want to provide it.", wait_text()).into(),
    }
}

fn request_secret() -> AnyOrquesterTool {
    todo!()
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([request_secret()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn secrets_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
