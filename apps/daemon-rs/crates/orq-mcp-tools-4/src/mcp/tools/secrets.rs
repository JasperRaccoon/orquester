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
use super::{chat_caller, object, own_chat_claim, set, tool_error};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    SECRET_REQUEST_NAME_MAX_CHARS, SECRET_REQUEST_PROMPT_MAX_CHARS, SECRET_REQUEST_PURPOSE_MAX_CHARS, SECRET_REQUEST_RESULT_KEY,
    SECRET_REQUEST_TIMEOUT_MS, SECRET_REQUEST_TOOL_NAME, SECRET_REQUEST_VALUE_KEY, SecretRequestOutcome, SecretRequestRecord,
};
use orq_mcp_catalog_1::mcp::catalog::contract::{
    AnyOrquesterTool, Audience, CallContext, OrquesterTool, ScopeContext, ScopeReads, Tier, ToolAnnotations, ToolResultKind, ToolSpec, ToolsetId,
    define_tool,
};
use orq_session_tools_1::session_tools::contract::{SessionSecretRequestInput, SessionSecretRequestResult};
use rt::json::{self, Map, Value};
use serde::Deserialize;
use serde_json::json;
use std::borrow::Cow;
use std::rc::Rc;
use zod::z;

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

#[derive(Deserialize)]
struct SecretArgs {
    name: String,
    prompt: String,
    purpose: Option<String>,
}

async fn run_request(args: SecretArgs, ctx: CallContext) -> rt::Result<Map<String, Value>> {
    let caller = chat_caller(&ctx.caller, SECRET_REQUEST_TOOL_NAME)?;
    let Some(requests) = &ctx.secret_requests else {
        return Err(tool_error("UNAVAILABLE", "Secret requests are not available here."));
    };
    let purpose = json::non_empty(args.purpose.as_deref()).map(str::to_owned);
    let input = SessionSecretRequestInput { name: args.name.clone(), prompt: args.prompt, purpose: purpose.clone() };
    let answer = requests.request(&caller.thread_id, input, ctx.signal.clone(), caller.delivered.clone()).await;
    let outcome = answer.outcome();
    let record = SecretRequestRecord { name: args.name, purpose, outcome };
    let mut result = object(json!({ SECRET_REQUEST_RESULT_KEY: record }));
    if let SessionSecretRequestResult::Provided { value } = answer {
        set(&mut result, SECRET_REQUEST_VALUE_KEY, value);
    }
    set(&mut result, "note", secret_request_note(outcome));
    Ok(result)
}

fn request_secret() -> AnyOrquesterTool {
    let spec = ToolSpec {
        name: SECRET_REQUEST_TOOL_NAME.into(),
        title: "Request a secret".into(),
        description: format!("Ask the user for a secret (API key, token, password) through a private card in this chat; waits up to {} and always ends with an outcome, not a transport error. The value never appears in the chat or its saved history. `secretRequest.outcome`: `provided` (`value` is the secret: use it directly where needed, e.g. an env var for one command; never print, echo, log or commit it, or repeat it), `declined` (don't ask again unprompted), `cancelled` (turn or session ended), `timed_out` (ask again only if still needed). Never ask for a secret in chat or invent one.", wait_text()),
        input: z::shape([
            ("name", z::string().trim().min(1).max(SECRET_REQUEST_NAME_MAX_CHARS).describe("The card's short title, e.g. `GITHUB_TOKEN`.")),
            ("prompt", z::string().trim().min(1).max(SECRET_REQUEST_PROMPT_MAX_CHARS).describe("To the user: what to enter, where to find or create it.")),
            ("purpose", z::string().trim().max(SECRET_REQUEST_PURPOSE_MAX_CHARS).optional().describe("What you will use it for.")),
        ]),
        audiences: vec![Audience::Chat],
        toolset: ToolsetId::Core,
        tier: Tier::Act.into(),
        annotations: ToolAnnotations {
            read_only_hint: Some(false),
            destructive_hint: Some(false),
            idempotent_hint: Some(false),
            open_world_hint: Some(false),
        },
        result_kind: ToolResultKind::Json,
    };
    // It changes nothing Orquester keeps: the card and the value live only as long as this call.
    let scope = async |_args: SecretArgs, ctx: ScopeContext| Ok(own_chat_claim(&ctx, ScopeReads::None, false));
    define_tool(
        OrquesterTool::new(spec, scope, run_request)
            // Asking for a credential is part of planning work that needs one (§4 row 44).
            .with_plan_safe()
            .with_secret_result_keys(&[SECRET_REQUEST_VALUE_KEY]),
    )
}

thread_local! {
    static FAMILY: Rc<[AnyOrquesterTool]> = Rc::from([request_secret()]);
}

/// This family in the catalog (`catalog/mod.rs`): every call returns the same tools.
pub fn secrets_family() -> Rc<[AnyOrquesterTool]> {
    FAMILY.with(Rc::clone)
}
