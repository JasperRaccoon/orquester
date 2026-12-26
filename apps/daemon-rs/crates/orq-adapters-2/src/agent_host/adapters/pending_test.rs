//! Port of apps/daemon/src/agent-host/adapters/pending.test.ts
//!
//! The PENDING snapshot each adapter seeds (spec §3.2 layer one).
//!
//! *T3: `apps/server/src/provider/makeManagedServerProvider.ts:69-73` (`initialSnapshot`), `apps/server/src/provider/Layers/ClaudeProvider.ts:595-640`
//! (`makePendingClaudeProvider`).*
//!
//! The invariants are asserted **across every adapter at once** rather than one test per provider: a new adapter inherits them, and a pending
//! shape that drifts on one provider fails here rather than on a VPS.
use super::{ADAPTER_IDS, ADAPTER_PENDING_SNAPSHOTS};
use orq_adapters_1::agent_host::adapters::pending::is_pending_snapshot;
use orq_agent_host_orchestration_1::registry_pkg::REGISTRY;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderAuth, ProviderAuthStatus, ProviderSnapshot, ProviderSnapshotStatus};

const CHECKED_AT: &str = "1970-01-01T00:00:00.000Z";

/// "is synchronous and self-describing"
#[test]
fn is_synchronous_and_self_describing() {
    for &id in ADAPTER_IDS {
        let snapshot = ADAPTER_PENDING_SNAPSHOTS[id](CHECKED_AT);
        assert_eq!(snapshot.id, id);
        let agents = REGISTRY.agents.iter().filter(|entry| entry.chat.as_ref().is_some_and(|chat| chat.adapter == id));
        let mut refs: Vec<&str> = agents.map(|entry| entry.id).collect();
        assert!(!refs.is_empty(), "{id:?}: the adapter serves a registered agent");
        refs.sort_unstable();
        let mut ref_ids = snapshot.ref_ids.clone();
        ref_ids.sort_unstable();
        assert_eq!(ref_ids, refs, "{id:?}");
        assert_eq!(snapshot.checked_at, CHECKED_AT, "{id:?}: the caller's clock, no I/O of its own");
        assert!(!snapshot.installed, "{id:?}");
        assert_eq!(snapshot.version, None, "{id:?}");
    }
}

/// "claims no verdict and is recognized as a pending seed"
#[test]
fn claims_no_verdict_and_is_a_pending_seed() {
    for &id in ADAPTER_IDS {
        let snapshot = ADAPTER_PENDING_SNAPSHOTS[id](CHECKED_AT);
        assert_eq!(snapshot.status, ProviderSnapshotStatus::Unknown, "{id:?}");
        assert_eq!(snapshot.auth.status, ProviderAuthStatus::Unknown, "{id:?}");
        assert!(is_pending_snapshot(&snapshot), "{id:?}");
    }
}

/// "isPendingSnapshot rejects a real probe result"
#[test]
fn is_pending_snapshot_rejects_a_real_probe_result() {
    let probed = |status: ProviderSnapshotStatus, auth: ProviderAuthStatus, installed: bool, message: Option<&str>| {
        is_pending_snapshot(&ProviderSnapshot {
            status,
            auth: ProviderAuth::new(auth),
            installed,
            message: message.map(str::to_owned),
            ..(ADAPTER_PENDING_SNAPSHOTS.opencode)(CHECKED_AT)
        })
    };
    assert!(!probed(ProviderSnapshotStatus::Ready, ProviderAuthStatus::Authenticated, true, None));
    // An uninstalled provider IS probed: it reached an `error` verdict.
    assert!(!probed(ProviderSnapshotStatus::Error, ProviderAuthStatus::Unknown, false, None));
    // The collision that makes the message load-bearing: OpenCode's "not installed" snapshot wears the same three flags as a pending seed,
    // and is a real verdict that must still be cached.
    let not_installed = "OpenCode is not installed. Orquester requires v0.15.0 or newer.";
    assert!(!probed(ProviderSnapshotStatus::Unknown, ProviderAuthStatus::Unknown, false, Some(not_installed)));
    let bare = probed(ProviderSnapshotStatus::Unknown, ProviderAuthStatus::Unknown, false, None);
    assert!(!bare, "no message at all is not a pending seed either");
}
