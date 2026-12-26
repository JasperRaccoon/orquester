//! Port of packages/api/src/workflows/agent-catalog.ts
//!
//! Automated workflows, the agent catalogue validation checks chains against (`unknown_agent` / `unknown_model`, spec §7.2),
//! built from what the host reports: the registry's chat agents and the provider snapshots' models.
//!
//! One rule for every judge of a chain: an agent's models count as LOADED only while its provider is `ready`, probed and the probe
//! read. Any other status may carry an adapter's bundled fallback list instead of the provider's own (a pending snapshot,
//! `unknown`; Claude's or Grok's after a failed probe, `degraded` / `error`), and a live slug missing from that list (`opus[1m]`)
//! must not refuse enabling: those models read as not known (`None`: a chain naming one is only warned about). The run gate does
//! not use this rule: it checks against whatever the host resolves at run time. Legacy models are listed: a definition saved
//! against one still runs. Matching stays exact (`validate_workflow`).
//!
//! TS's inputs are structural; here a caller fills these structs from its own shapes.
use super::validate::WorkflowAgentCatalog;

/// One chat agent as the catalogue reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowCatalogAgentSource {
    /// Registry refId (claude, codex, grok, opencode).
    pub id: String,
    /// The registry's: `Some(false)` when the agent's CLI was not found on this host. Copied to the catalogue as it is.
    pub enabled: Option<bool>,
    /// Its provider snapshot's status; only `ready` makes its models count (`None`: no snapshot).
    pub status: Option<String>,
    /// Its provider's model slugs (legacy ones included); `None` reads as none.
    pub models: Option<Vec<String>>,
}

/// True when a provider's model list is its own, live one: its snapshot is `ready`. Anything else (pending, degraded, errored,
/// absent, a status this build does not know) may be a fallback list.
pub fn provider_models_are_live(status: Option<&str>) -> bool {
    status == Some("ready")
}

/// The catalogue of `agents`, by the module's rule. Empty slugs are left out.
pub fn to_workflow_agent_catalog(agents: &[WorkflowCatalogAgentSource]) -> WorkflowAgentCatalog {
    todo!()
}

/// [`WorkflowCatalogRegistryEntry::chat`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowCatalogRegistryChat {
    /// Adapter id.
    pub adapter: String,
}

/// A registry entry as the join reads it: only one with a chat adapter is a chat agent.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowCatalogRegistryEntry {
    pub id: String,
    pub enabled: bool,
    pub chat: Option<WorkflowCatalogRegistryChat>,
}

/// A provider snapshot as the join reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowCatalogProviderSnapshot {
    /// Adapter id.
    pub id: String,
    /// Registry ids the adapter serves.
    pub ref_ids: Option<Vec<String>>,
    pub status: Option<String>,
    /// Model slugs.
    pub models: Option<Vec<String>>,
}

/// The catalogue from the registry's entries and the provider snapshots: each chat agent (an entry with a chat adapter) with its
/// adapter's snapshot, the one whose id is the entry's adapter, else one that lists the entry among its `ref_ids`. The same join
/// the daemon's `load_agents` makes.
pub fn workflow_agent_catalog_from_snapshots(
    registry_agents: &[WorkflowCatalogRegistryEntry],
    providers: &[WorkflowCatalogProviderSnapshot],
) -> WorkflowAgentCatalog {
    todo!()
}

/// A stable fingerprint of a catalogue (or of none), for caches keyed on what validation reads: agents by id, each with its
/// enabled flag and its models in order ("?" while not loaded).
pub fn workflow_agent_catalog_key(catalog: Option<&WorkflowAgentCatalog>) -> String {
    todo!()
}
