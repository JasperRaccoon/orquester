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
use fastify::Fastify;
use orq_api_agent_chat_13::api_pkg::agent_chat::CallerPrincipal;

/// What [`mint_principal_token`] answers. Dropping it does NOT release the token (callers may keep only `token`): call
/// [`release`](Self::release).
pub struct MintedPrincipalToken {
    /// Goes in the `PRINCIPAL_TOKEN_HEADER` of one request.
    pub token: String,
}

impl MintedPrincipalToken {
    /// Drops the token from the registry; nothing when it was already used or released.
    pub fn release(&self) {
        todo!()
    }
}

/// Mint a single-use token for (a copy of) `principal`. The caller sends it in `PRINCIPAL_TOKEN_HEADER` and MUST call `release()` once its
/// request settled, resolved or not.
pub fn mint_principal_token(principal: &CallerPrincipal) -> MintedPrincipalToken {
    todo!()
}

/// Consume `token`: its principal when live, else `None`. A token resolves at most once.
pub fn resolve_principal_token(token: &str) -> Option<CallerPrincipal> {
    todo!()
}

/// Decorate the request with `principal` (`request.get::<CallerPrincipal>("principal")`, always set) and resolve the token header on EVERY
/// request of `app`. Install it on both apps, after the bearer hook (an unauthenticated request never reaches the registry). The header is
/// removed once read, so nothing downstream (a proxy to the agent host, a log) can see it.
pub fn register_principal_hook(app: &Fastify) {
    todo!()
}

/// The external MCP credential's stable id (`CallerPrincipal::External::credential_id`): a hash of the credential's IDENTITY (the configured
/// username), never of the bearer or its secret half.
pub fn external_credential_id(username: Option<&str>) -> String {
    todo!()
}

/// Remote transport only: remove the socket-trusted fields (`causedBy`, an interrupt's `cause`) from turn, merge-back and interrupt bodies
/// before any route sees them. Applies to every request on the remote app: the GUI, a direct REST client, and the external `/mcp`'s own
/// in-process calls (external turns start a fresh exchange, spec §13).
pub fn register_remote_field_stripping(app: &Fastify) {
    todo!()
}
