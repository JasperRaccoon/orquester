//! Port of apps/daemon/src/mcp/principal.ts
//!
//! The principal plumbing (unified MCP design 2026-10-15; `api_pkg::agent_chat::principal` is the contract): ONE process-wide
//! `nonce → {principal, expires_at}` registry (a thread local: the daemon is one thread), the `on_request` hook both apps install, the
//! external `/mcp` credential id, and the remote transport's stripping of socket-trusted body fields.
//!
//! Who is which principal:
//! - `agent`: minted by the catalog executor (`executor.rs`) for every daemon request a chat caller's tool makes.
//! - `external`: minted by the external `/mcp` transport (`server.rs`) for every daemon request an external MCP client's tool call
//!   makes, with [`external_credential_id`].
//! - `user`: every request WITHOUT a token: the GUI on either app, a local CLI on the socket, the daemon's own workers through the
//!   internal client, and a remote client calling the REST API directly with the bearer. That last one is the user acting: the bearer is
//!   the user's own credential, and only tool calls through `/mcp` are an external agent.
//!
//! Token rules (hard): ≥ 128 bits of CSPRNG, base64url; single use (consumed on the first resolve, released by the minter once its request
//! settled); 30 s from minting to resolve; never logged, echoed, stored or forwarded; a request that carries the header with an unknown,
//! used or expired token is refused 401 `PRINCIPAL_TOKEN_INVALID`, never downgraded to `user`.
use fastify::{Fastify, Payload};
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatCommandName, CallerPrincipal, PRINCIPAL_TOKEN_HEADER, PRINCIPAL_TOKEN_INVALID, PRINCIPAL_TOKEN_MIN_BYTES, PRINCIPAL_TOKEN_TTL_MS,
    USER_PRINCIPAL, agent_chat_command_path, agent_chat_routes, strip_remote_interrupt_fields, strip_remote_merge_back_fields, strip_remote_turn_fields,
};
use serde_json::{Value, json};
use std::cell::RefCell;

struct Entry {
    principal: CallerPrincipal,
    expires_at: i64,
}

thread_local! {
    /// The registry: both apps resolve against the same nonces.
    static LIVE: RefCell<IndexMap<String, Entry>> = RefCell::default();
}

/// What [`mint_principal_token`] answers. Dropping it does NOT release the token (callers may keep only `token`): call
/// [`release`](Self::release).
pub struct MintedPrincipalToken {
    /// Goes in the `PRINCIPAL_TOKEN_HEADER` of one request.
    pub token: String,
}

impl MintedPrincipalToken {
    /// Drops the token from the registry; nothing when it was already used or released.
    pub fn release(&self) {
        LIVE.with_borrow_mut(|live| live.shift_remove(&self.token));
    }
}

/// Mint a single-use token for (a copy of) `principal`. The caller sends it in `PRINCIPAL_TOKEN_HEADER` and MUST call `release()` once its
/// request settled, resolved or not.
pub fn mint_principal_token(principal: &CallerPrincipal) -> MintedPrincipalToken {
    let now = rt::time::now_ms();
    let token = rt::base64::encode_url(rt::crypto::random_bytes(PRINCIPAL_TOKEN_MIN_BYTES));
    LIVE.with_borrow_mut(|live| {
        // Drop every expired entry (cheap: the registry holds only in-flight requests).
        live.retain(|_, entry| entry.expires_at > now);
        live.insert(token.clone(), Entry { principal: principal.clone(), expires_at: now + PRINCIPAL_TOKEN_TTL_MS });
    });
    MintedPrincipalToken { token }
}

/// Consume `token`: its principal when live, else `None`. A token resolves at most once.
pub fn resolve_principal_token(token: &str) -> Option<CallerPrincipal> {
    let entry = LIVE.with_borrow_mut(|live| live.shift_remove(token))?;
    (entry.expires_at > rt::time::now_ms()).then_some(entry.principal)
}

/// Decorate the request with `principal` (`request.get::<CallerPrincipal>("principal")`, always set) and resolve the token header on EVERY
/// request of `app`. Install it on both apps, after the bearer hook (an unauthenticated request never reaches the registry). The header is
/// removed once read, so nothing downstream (a proxy to the agent host, a log) can see it.
pub fn register_principal_hook(app: &Fastify) {
    app.decorate_request("principal");
    app.on_request(|request, reply| async move {
        request.set("principal", USER_PRINCIPAL);
        if !request.headers().has(PRINCIPAL_TOKEN_HEADER) {
            return Ok(Payload::Undefined);
        }
        let raw = request.header(PRINCIPAL_TOKEN_HEADER);
        request.delete_header(PRINCIPAL_TOKEN_HEADER);
        let Some(principal) = raw.and_then(|raw| resolve_principal_token(&raw)) else {
            // Never echo the token, never say which rule it failed.
            return reply.code(401).send(json!({ "code": PRINCIPAL_TOKEN_INVALID, "message": "The request's principal token is not valid." }));
        };
        request.set("principal", principal);
        Ok(Payload::Undefined)
    });
}

/// The external MCP credential's stable id (`CallerPrincipal::External::credential_id`): a hash of the credential's IDENTITY (the configured
/// username), never of the bearer or its secret half.
pub fn external_credential_id(username: Option<&str>) -> String {
    let digest = rt::crypto::sha256_hex(format!("orquester-external-mcp-credential\0{}", username.unwrap_or_default()));
    format!("cred_{}", &digest[..24])
}

/// A route pattern: the path helpers encode the `:` of `:id`.
fn route_pattern(path: &str) -> String {
    rt::uri::decode_uri_component(path).unwrap_or_else(|_| path.to_owned())
}

/// Remote transport only: remove the socket-trusted fields (`causedBy`, an interrupt's `cause`) from turn, merge-back and interrupt bodies
/// before any route sees them. Applies to every request on the remote app: the GUI, a direct REST client, and the external `/mcp`'s own
/// in-process calls (external turns start a fresh exchange, spec §13).
pub fn register_remote_field_stripping(app: &Fastify) {
    let turn = route_pattern(&agent_chat_command_path(":id", AgentChatCommandName::Turn));
    let merge_back = route_pattern(&agent_chat_routes::merge_back(":id"));
    let interrupt = route_pattern(&agent_chat_command_path(":id", AgentChatCommandName::Interrupt));
    let strips: [(String, fn(Value) -> Value); 3] =
        [(turn, strip_remote_turn_fields), (merge_back, strip_remote_merge_back_fields), (interrupt, strip_remote_interrupt_fields)];
    app.pre_validation(move |request, _reply| {
        if request.method() == "POST"
            && let Some(route) = request.route_options().url
            && let Some((_, strip)) = strips.iter().find(|(pattern, _)| *pattern == route)
            && let Some(body @ Value::Object(_)) = request.body_value()
        {
            request.set_body(strip(body));
        }
        async { Ok(()) }
    });
}
