//! Port of packages/api/src/agent-chat/principal.ts
//!
//! Who is acting on a daemon route.
//!
//! Several routes behave differently when the caller is an in-chat AGENT acting through an Orquester tool, or an EXTERNAL MCP
//! client: what an agent creates is stamped `agentCreated` / `createdBy: agent`, an agent-created prompt may be pinned only by
//! the user, notify rate limits key on the chat or the external credential, and only a person answers cards. That fact must
//! never come from anything a network client can write: not a body field, not a header value it chooses.
//!
//! ## How the principal travels
//!
//! 1. **One process-wide registry.** The daemon holds ONE in-memory `nonce → {principal, expiresAt}` registry shared by both
//!    apps (unix-socket and remote HTTP).
//! 2. **Minting.** Only in-process callers mint: the catalog executor for chat callers (`agent`) and the external `/mcp`
//!    transport for its tool calls (`external`, with the id of the bearer that authenticated the MCP session, never the bearer).
//!    Each `DaemonApi` request with a principal mints a fresh nonce and sends it in [`PRINCIPAL_TOKEN_HEADER`]. An injected
//!    request never crosses the network, so a network client never sees a live nonce.
//! 3. **Token requirements (hard):**
//!    - at least [`PRINCIPAL_TOKEN_MIN_BYTES`] bytes from the CSPRNG, encoded base64url;
//!    - SINGLE-USE: consumed (deleted) on its first resolve, and deleted by the minter after the inject settles whether or not
//!      it was resolved;
//!    - short expiry ([`PRINCIPAL_TOKEN_TTL_MS`] from minting to resolve);
//!    - never logged, echoed in a response or error, stored, or forwarded to the agent host;
//!    - a request that CARRIES the header with an unknown, already-used or expired token is refused 401
//!      `PRINCIPAL_TOKEN_INVALID`, never silently downgraded to `user`.
//! 4. **Resolving.** An `onRequest` hook on BOTH apps resolves the header against the registry and decorates the request, then
//!    removes the header. A request without the header is `user` on either app (the GUI over HTTP or the socket, a local CLI).
//!
//! ## Which fields are gated how
//!
//! **Principal-gated**: honoured only when the request's principal is the matching agent ([`is_agent_principal_for`]); ignored
//! for every other caller, socket callers included:
//! - `CreateAgentChatSessionFields.lineage.agentCreated` (principal = agent of `parentThreadId`);
//! - `ForkSessionRequest.agentCreated` (principal = agent of the forked chat);
//! - saved-prompt `createdBy`: derived from the principal, never read from a body;
//! - the pin refusal for agent-created prompts (only `user` may pin one; the others get 403 `AGENT_PROMPT_PIN_REFUSED`);
//! - push-notify rate-limit keys (agent → its chat; external → its credential; user → none);
//! - refusals of `agent` principals on card answers and grant revocation (403): only a person answers cards or revokes grants;
//! - the Device panel's `/api/devices/leases/:leaseId/user-action` buttons: only `user` may act (403 otherwise).
//!
//! **Socket-trusted**: honoured from ANY unix-socket / in-process caller (trusted local control) and STRIPPED by the remote
//! transport before the route sees the body: `TurnCommandBody.causedBy`, `MergeBackRequest.causedBy`,
//! `InterruptCommandBody.cause`, and every field of the reply-subscription routes, which exist on the socket app only (when the
//! request carries an agent principal, its `threadId` must equal `fromThreadId`, 403 otherwise).
//!
//! ## Trust assumption
//!
//! The unix socket is unauthenticated, trusted local control. An agent that runs shell commands as the daemon's OS user can
//! reach it. Cards, denials, grants and principals protect against model mistakes and injected tool calls, not against an agent
//! deliberately subverting its host. Nothing here may be weakened on the REMOTE app on that ground: there, socket-trusted fields
//! are stripped and only live in-process tokens carry a principal.

use serde::{Deserialize, Serialize};

/// The server-stamped principal of one request.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CallerPrincipal {
    /// The GUI (desktop, web) or a local client: any request without a principal token.
    #[default]
    User,
    /// An external MCP client, minted by the external `/mcp` transport.
    #[serde(rename_all = "camelCase")]
    External {
        /// Its bearer's id (never the bearer).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credential_id: Option<String>,
    },
    /// An in-chat agent, minted by the catalog executor.
    Agent(AgentPrincipal),
}

/// The `agent` case of [`CallerPrincipal`]; its `kind` is written by the enum.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPrincipal {
    /// The calling chat (= session id).
    pub thread_id: String,
    /// Its canonical project root; "" when it has none.
    pub project_path: String,
    /// Its agent adapter id (for `createdBy.agent`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Its tab title when the call ran (for `createdBy.title`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The running turn's exchange (`causedBy` of the turn the call came from), when agent-caused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange: Option<PrincipalExchange>,
}

/// [`AgentPrincipal::exchange`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrincipalExchange {
    pub id: String,
    #[serde(with = "rt::serde_ext::int")]
    pub hop: i64,
}

impl CallerPrincipal {
    /// The principal's `kind`.
    pub const fn kind(&self) -> &'static str {
        match self {
            CallerPrincipal::User => "user",
            CallerPrincipal::External { .. } => "external",
            CallerPrincipal::Agent(_) => "agent",
        }
    }

    /// The agent, when the principal is one.
    pub const fn as_agent(&self) -> Option<&AgentPrincipal> {
        match self {
            CallerPrincipal::Agent(agent) => Some(agent),
            _ => None,
        }
    }
}

impl From<AgentPrincipal> for CallerPrincipal {
    fn from(agent: AgentPrincipal) -> Self {
        CallerPrincipal::Agent(agent)
    }
}

/// The header that carries a principal NONCE (never a serialised principal); resolved on both apps.
pub const PRINCIPAL_TOKEN_HEADER: &str = "x-orquester-principal-token";
/// Minimum nonce entropy: 16 bytes (128 bits) from the CSPRNG.
pub const PRINCIPAL_TOKEN_MIN_BYTES: usize = 16;
/// A nonce is valid this long after minting (it is consumed on first resolve anyway).
pub const PRINCIPAL_TOKEN_TTL_MS: i64 = 30_000;
/// 401 code for a request carrying an unknown, used or expired principal token.
pub const PRINCIPAL_TOKEN_INVALID: &str = "PRINCIPAL_TOKEN_INVALID";

/// The principal of a request that carries no token.
pub const USER_PRINCIPAL: CallerPrincipal = CallerPrincipal::User;

/// The agent when a principal-gated hint may be honoured (the principal is that very agent), else `None`: the TS type guard.
pub fn is_agent_principal_for<'a>(principal: Option<&'a CallerPrincipal>, thread_id: &str) -> Option<&'a AgentPrincipal> {
    principal.and_then(CallerPrincipal::as_agent).filter(|agent| agent.thread_id == thread_id)
}
