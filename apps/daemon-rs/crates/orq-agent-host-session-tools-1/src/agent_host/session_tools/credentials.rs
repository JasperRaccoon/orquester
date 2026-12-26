//! Port of apps/daemon/src/agent-host/session-tools/credentials.ts
//!
//! The thread-scoped session-tool credentials (design §1.2).
//!
//! Every provider session that reaches the loopback endpoint (Codex, Grok, OpenCode) is issued a fresh random credential: 32
//! bytes, base64url. The host keeps only its SHA-256 → `{threadId, grantId}`; the raw value leaves this module once, to the
//! adapter, which hands it to its provider through child env or a protocol frame: never argv, never a log, never a file.
//!
//! Issuing for a thread revokes that thread's earlier credentials (a relaunch makes the old one useless at once), and an adapter
//! revokes its own when its session ends. An unknown or revoked credential is a 401 at the endpoint, so a credential can only
//! ever act as the one thread it was issued for. A host restart forgets them all.
// Ported in spirit from T3 Code (MIT): `apps/server/src/mcp/McpSessionRegistry.ts` (hash-only storage, revoke-on-reissue).
use indexmap::IndexMap;
use rt::events::{Emitter, Subscription};
use rt::http::HeaderValue;
use rt::{base64, crypto, str16};
use std::cell::RefCell;

/// What a verified credential resolves to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionToolGrantScope {
    pub thread_id: String,
    /// One issue; what an in-flight call is filed under, so a revoke can abort it.
    pub grant_id: String,
}

/// A fresh credential and its scope. No `Debug`: the token must not reach a log.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedCredential {
    pub thread_id: String,
    /// See [`SessionToolGrantScope::grant_id`].
    pub grant_id: String,
    /// The raw credential. Handed to the provider once; never stored here.
    pub token: String,
}

fn hash_token(token: &str) -> String {
    crypto::sha256_hex(token)
}

/// The live credentials of one host. Shared as `Rc<SessionToolCredentials>`.
#[derive(Default)]
pub struct SessionToolCredentials {
    /// SHA-256 hex → scope.
    by_hash: RefCell<IndexMap<String, SessionToolGrantScope>>,
    revoke_listeners: Emitter<SessionToolGrantScope>,
}

impl SessionToolCredentials {
    /// No credential issued yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Issue a credential for `thread_id`, revoking every earlier one of that thread.
    pub fn issue(&self, thread_id: &str) -> IssuedCredential {
        self.revoke_thread(thread_id);
        let token = base64::encode_url(crypto::random_bytes(32));
        let scope = SessionToolGrantScope { thread_id: thread_id.to_owned(), grant_id: crypto::random_uuid() };
        self.by_hash.borrow_mut().insert(hash_token(&token), scope.clone());
        IssuedCredential { thread_id: scope.thread_id, grant_id: scope.grant_id, token }
    }

    /// The scope of a live credential, or `None` for an unknown, revoked or malformed one.
    pub fn verify(&self, token: Option<&str>) -> Option<SessionToolGrantScope> {
        let token = token.filter(|token| !token.is_empty() && str16::len(token) <= 512)?;
        self.by_hash.borrow().get(&hash_token(token)).cloned()
    }

    /// Revoke one issue. Idempotent.
    pub fn revoke_grant(&self, grant_id: &str) {
        self.revoke_where(|scope| scope.grant_id == grant_id);
    }

    /// Revoke every credential of a thread. Idempotent.
    pub fn revoke_thread(&self, thread_id: &str) {
        self.revoke_where(|scope| scope.thread_id == thread_id);
    }

    /// Revoke every credential.
    pub fn revoke_all(&self) {
        self.revoke_where(|_| true);
    }

    /// Told after each revoke, so the calls a credential started are aborted with it. It listens until `off()`; dropping the
    /// subscription does not unsubscribe.
    pub fn on_revoke(&self, listener: impl Fn(&SessionToolGrantScope) + 'static) -> Subscription {
        self.revoke_listeners.on(listener)
    }

    fn revoke_where(&self, predicate: impl Fn(&SessionToolGrantScope) -> bool) {
        let live = self.by_hash.borrow().clone();
        for (hash, scope) in &live {
            if !predicate(scope) {
                continue;
            }
            self.by_hash.borrow_mut().shift_remove(hash);
            self.revoke_listeners.emit(scope);
        }
    }
}

/// The credential in an `Authorization: Bearer …` header (`req.headers().0.get("authorization")`), or `None`.
pub fn bearer_token(header: Option<&HeaderValue>) -> Option<String> {
    let value = header.and_then(HeaderValue::first)?;
    rt::re!(r"^Bearer\s+(\S+)\s*$", "i").exec(value)?.get(1).map(str::to_owned)
}

#[cfg(test)]
#[path = "credentials_test.rs"]
mod credentials_test;
