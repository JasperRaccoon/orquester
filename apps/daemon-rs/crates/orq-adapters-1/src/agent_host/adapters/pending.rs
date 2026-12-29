//! Port of apps/daemon/src/agent-host/adapters/pending.ts
//!
//! Pending snapshots seed the registry synchronously before cache reads and probes. They use unknown status/auth and `installed: false`: status
//! "error" would raise the client's "sign in again" toast for a provider nobody has looked at. Each carries the best model catalog the adapter
//! can name without I/O: a snapshot with no model is unlaunchable.
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/makeManagedServerProvider.ts:69-73` (`initialSnapshot(settings)`) and
//! `apps/server/src/provider/Layers/ClaudeProvider.ts:595-640` (`makePendingClaudeProvider`).
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderAuthStatus, ProviderSnapshot, ProviderSnapshotStatus};

/// The sentence's invariant tail: the part that does not vary by provider.
const PENDING_MESSAGE_SUFFIX: &str = "provider status has not been checked in this session yet.";

/// T3's exact sentence, per provider (`Codex`, `OpenCode`, …).
pub fn pending_status_message(label: &str) -> String {
    format!("{label} {PENDING_MESSAGE_SUFFIX}")
}

/// True for a snapshot that has never been probed in this host process. It reads `status`, `auth.status`, `installed` and `message`: the
/// message distinguishes a pending seed from a probed, missing CLI, which has the same other fields and must still be cached.
pub fn is_pending_snapshot(snapshot: &ProviderSnapshot) -> bool {
    snapshot.status == ProviderSnapshotStatus::Unknown
        && snapshot.auth.status == ProviderAuthStatus::Unknown
        && !snapshot.installed
        && snapshot.message.as_ref().is_some_and(|message| message.ends_with(PENDING_MESSAGE_SUFFIX))
}
