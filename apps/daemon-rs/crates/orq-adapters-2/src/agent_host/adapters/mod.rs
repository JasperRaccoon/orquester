//! Port of apps/daemon/src/agent-host/adapters/index.ts
//!
//! Agent host: the adapter registry (spec §3.2, §4.1). A static `id → AdapterFactory`, linked in: a surviving host never loads changed code after
//! a deploy (§8).
use orq_adapter_antigravity_1::agent_host::adapters::antigravity::{create_antigravity_adapter, pending_antigravity_snapshot};
use orq_adapter_claude_6::agent_host::adapters::claude::{create_claude_adapter, pending_claude_snapshot};
use orq_adapter_codex_6::agent_host::adapters::codex::{create_codex_adapter, pending_codex_snapshot};
use orq_adapter_opencode_5::agent_host::adapters::opencode::{OPENCODE_SNAPSHOT_TIMEOUT_MS, create_open_code_adapter, pending_open_code_snapshot};
use orq_agent_host_boxes_1::agent_host::adapter::AdapterFactory;
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, ProviderSnapshot};
use orq_html_preview_1::agent_host::adapters::grok::{create_grok_adapter, pending_grok_snapshot};
use std::rc::Rc;

/// TS `Record<AgentAdapterId, T>`: `TABLE[id]`, `TABLE.get(id)` or `TABLE.codex`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdapterRecord<T> {
    pub claude: T,
    pub codex: T,
    pub opencode: T,
    pub grok: T,
    pub antigravity: T,
}
impl<T> AdapterRecord<T> {
    /// The entry of one of [`ADAPTER_IDS`]; panics for an id this build does not know, which none of its callers has.
    pub const fn get(&self, id: AgentAdapterId) -> &T {
        match id {
            AgentAdapterId::Claude => &self.claude,
            AgentAdapterId::Codex => &self.codex,
            AgentAdapterId::Opencode => &self.opencode,
            AgentAdapterId::Grok => &self.grok,
            AgentAdapterId::Antigravity => &self.antigravity,
            AgentAdapterId::Unknown(_) => panic!("not one of ADAPTER_IDS"),
        }
    }
}
impl<T> std::ops::Index<AgentAdapterId> for AdapterRecord<T> {
    type Output = T;
    fn index(&self, id: AgentAdapterId) -> &T {
        self.get(id)
    }
}

/// `checked_at` → the adapter's pending snapshot.
pub type PendingSnapshotFn = fn(&str) -> ProviderSnapshot;

/// The §3.2 PENDING snapshot per adapter, as a **module-level function** rather than a method: the snapshot registry seeds itself at construction,
/// before any adapter has been acquired (adapters are built inside the host's `ready` promise, the registry before it). The adapter's own
/// `pending_snapshot()` shares the implementation, so the two cannot drift.
///
/// *T3: `apps/server/src/provider/makeManagedServerProvider.ts:69-73`: `initialSnapshot(settings)` is likewise an input to the provider's
/// construction, not something read off a built provider.*
pub static ADAPTER_PENDING_SNAPSHOTS: AdapterRecord<PendingSnapshotFn> = AdapterRecord {
    claude: pending_claude_snapshot,
    codex: pending_codex_snapshot,
    opencode: pending_open_code_snapshot,
    grok: pending_grok_snapshot,
    antigravity: pending_antigravity_snapshot,
};

/// Every adapter id, in the order Settings and the launch picker show them.
pub const ADAPTER_IDS: &[AgentAdapterId] =
    &[AgentAdapterId::Claude, AgentAdapterId::Codex, AgentAdapterId::Opencode, AgentAdapterId::Grok, AgentAdapterId::Antigravity];

/// Per-adapter snapshot ceilings, for the probes the default auth window is too short for (E9); `None` takes the default. Data, not a branch at the
/// call site: an adapter that needs a longer leash says so here and the registry reads it.
///
/// OpenCode starts a per-project server. Antigravity's explicit catalog refresh asks the ACP server for each model's thinking levels.
pub static SNAPSHOT_TIMEOUTS_MS: AdapterRecord<Option<i64>> = AdapterRecord {
    claude: None,
    codex: None,
    opencode: Some(OPENCODE_SNAPSHOT_TIMEOUT_MS),
    grok: None,
    antigravity: Some(AGENT_HOST_DEADLINES.cold_snapshot_ms),
};

/// The factory of an adapter.
pub fn adapter_factory(id: AgentAdapterId) -> AdapterFactory {
    match id {
        AgentAdapterId::Claude => Rc::new(|context| Box::pin(create_claude_adapter(context))),
        AgentAdapterId::Codex => Rc::new(|context| Box::pin(create_codex_adapter(context))),
        AgentAdapterId::Opencode => Rc::new(|context| Box::pin(create_open_code_adapter(context))),
        AgentAdapterId::Grok => Rc::new(|context| Box::pin(create_grok_adapter(context))),
        AgentAdapterId::Antigravity => Rc::new(|context| Box::pin(create_antigravity_adapter(context))),
        AgentAdapterId::Unknown(id) => Rc::new(move |_| Box::pin(async move { Err(rt::Error::new(format!("No adapter \"{id}\""))) })),
    }
}

/// Whether `value` spells an adapter id. To get the id itself: [`AgentAdapterId::from_name`].
pub fn is_agent_adapter_id(value: &str) -> bool {
    ADAPTER_IDS.iter().any(|id| id.as_str() == value)
}

#[cfg(test)]
mod auth_status_test;
#[cfg(test)]
mod claude {
    mod rollback_test;
}
#[cfg(test)]
mod pending_test;
