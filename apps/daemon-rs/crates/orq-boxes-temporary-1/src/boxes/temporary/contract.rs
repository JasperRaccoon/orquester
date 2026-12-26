//! Port of apps/daemon/src/boxes/temporary/contract.ts
//!
//! Temporary boxes for agent chats (Ephemeral AI VMs spec §13): the seam to the box service and the shapes of the streaming
//! `DaemonApi` box operations.
//!
//! [`TemporaryBoxes`] is implemented by the box service (`boxes/service`) and handed to
//! [`TemporaryBoxTools::connect`](super::tools::TemporaryBoxTools::connect) in the daemon's wiring; the routes and the
//! `DaemonApi` box operations are thin calls into it plus the ownership rule (a chat reaches only the boxes it created). Types
//! only.
use async_trait::async_trait;
use orq_api_5::api_pkg::{BoxDestroyedReason, BoxKind, BoxProviderId, BoxSummary};
use rt::Result;
use rt::events::Subscription;
use std::rc::Rc;

// The DaemonApi box operations (`mcp/daemon_api.rs`) are declared in the contracts crate.
pub use orq_contracts_1::mcp::daemon_api_contract::{
    BoxBackgroundResult, BoxChatFile, BoxExecRequest, BoxExecResult, BoxForegroundResult, BoxForwardResult, BoxJobOutput, BoxOutputTail, BoxShell,
    BoxTransferKind, BoxTransferRequest, BoxTransferResult,
};

/// What `create_box` asks the service for, once the owner approved it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateTemporaryBoxInput {
    /// The calling chat (= session id): the box's owner.
    pub thread_id: String,
    pub kind: BoxKind,
    /// The approved provider/size/region/image (always set by the tools; optional for other callers).
    pub provider: Option<BoxProviderId>,
    pub size: Option<String>,
    pub region: Option<String>,
    pub image: Option<String>,
    /// The time limit: the service sets `deadlineAt = now + lifetimeMinutes` and destroys the box then (`time-limit`).
    pub lifetime_minutes: i64,
    /// The agent's short purpose (`BoxSummary.purpose_note`).
    pub purpose_note: String,
}

/// The box service's temporary-box surface. Errors: an [`rt::Error`] carrying `code` (a `BoxErrorCode`) and a message written
/// for the agent and the owner, never a secret; any other error is reported as an internal failure without its text.
#[async_trait(?Send)]
pub trait TemporaryBoxes {
    /// Persist the record (`purpose: "temporary"`, `threadId`, state `provisioning`) BEFORE any billable provider call and start
    /// provisioning (create → connect → ready). Resolves with the summary once the record exists; readiness and failure arrive
    /// as changes ([`TemporaryBoxes::on_change`]).
    async fn create_temporary_box(&self, input: CreateTemporaryBoxInput) -> Result<BoxSummary>;
    /// Destroy a box and wait for the provider to confirm. Idempotent: an already destroyed box resolves. Fails when the provider
    /// refused (the record is then `destroy-failed`).
    async fn destroy_box(&self, box_id: &str, reason: BoxDestroyedReason) -> Result<()>;
    /// Every box the service knows (destroyed ones included, while their records last).
    fn list(&self) -> Vec<BoxSummary>;
    fn get(&self, box_id: &str) -> Option<BoxSummary>;
    /// `listener(box_id)`: fires on every change of a box (state, connection, setup step).
    fn on_change(&self, listener: Rc<dyn Fn(&str)>) -> Subscription;
}

/// A chat's `orq-<name>` alias of a box, and the exact command that opens a shell with it where the chat runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemporaryBoxSshAlias {
    pub alias: String,
    pub command: String,
}

/// Agent SSH (spec 2026-11-22 §4.3, `boxes/agent-ssh/`): a chat's alias of a box. `None` while it has none (not ready yet, no
/// SSH server on the box, revoked).
#[async_trait(?Send)]
pub trait TemporaryBoxSsh {
    fn alias_for(&self, thread_id: &str, box_id: &str) -> Option<TemporaryBoxSshAlias>;
    /// [`TemporaryBoxSsh::alias_for`] once the alias work in flight for the box is done (bounded): `create_box` answers with it.
    async fn settled(&self, thread_id: &str, box_id: &str) -> Result<Option<TemporaryBoxSshAlias>>;
}
