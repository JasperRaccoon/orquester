//! Port of packages/api/src/agent-chat/pending.ts
//!
//! Pending approvals and questions, derived from the activity fold (spec §5.1, §6.2), from T3 Code (MIT)
//! `packages/client-runtime/src/pendingRequests.ts`.
//!
//! - The fold keeps a **tombstone set**: a `*.resolved` row (including the `user-input.resolved` row `/dismiss` appends)
//!   closes the request id, so a `*.requested` row arriving out of order can never reopen it.
//! - A `provider.*.respond.failed` row closes a request **only** when its detail says the request was stale or unknown;
//!   any other failure leaves it open so the user can retry.
//! - A question with no decodable option and no custom-answer flag is dropped rather than shown as an unanswerable card.

use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{PendingRequests, ThreadActivityItem};
use std::borrow::Borrow;

/// The six activity kinds [`derive_pending_requests`] reads.
pub const REQUEST_ACTIVITY_KINDS: [&str; 6] = [
    "approval.requested",
    "approval.resolved",
    "provider.approval.respond.failed",
    "user-input.requested",
    "user-input.resolved",
    "provider.user-input.respond.failed",
];

/// Tombstones whose closing row is no longer in the list handed to [`derive_pending_requests`].
#[derive(Clone, Copy, Debug, Default)]
pub struct DerivePendingRequestsOptions<'a> {
    /// The ids already resolved.
    pub closed: Option<&'a IndexSet<String>>,
    /// When each was resolved. An id in `closed` without a stamp closes unconditionally.
    pub closed_at: Option<&'a IndexMap<String, String>>,
}

/// Reduce request state once for the host and every client. Takes a slice of rows or of `Rc`s of them.
///
/// **Tombstones are ORDER-AWARE.** A resolution closes the request that *precedes* it; a request stamped strictly *after*
/// it is a different request that reuses the id (Codex restarts its counter with each provider session) and opens fresh.
/// `closed` covers the ids whose resolution is no longer IN the list, `closed_at` when that resolution happened.
pub fn derive_pending_requests<A: Borrow<ThreadActivityItem>>(activities: &[A], options: DerivePendingRequestsOptions<'_>) -> PendingRequests {
    todo!()
}
