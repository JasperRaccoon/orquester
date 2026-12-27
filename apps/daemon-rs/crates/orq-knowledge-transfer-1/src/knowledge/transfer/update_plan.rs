//! Port of apps/daemon/src/knowledge/transfer/update-plan.ts
//!
//! Knowledge Graph plugin: updating a copy from a newer graph file (spec
//! docs/superpowers/specs/2026-12-12-knowledge-graph-update-from-file-design.md): the plan a preview computes (`update_preview.rs`) and an
//! update applies (`update_build.rs`). Both read the same unpacked file and the same copy, so what the preview says is what the update does.
use indexmap::IndexMap;
use orq_config_3::config_pkg::KnowledgeGraphBaselineRecord;

/// What the file adds, updates and removes (`ApplyKnowledgeGraphUpdateResponse::applied`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeGraphUpdatePlanCounts {
    pub added: i64,
    pub updated: i64,
    pub removed: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeGraphUpdatePlan {
    /// Every entry the file has (all of them land in the copy, as the file has them).
    pub file_entry_ids: Vec<String>,
    /// The copy's own entries: in the copy, not in the file, and not in the baseline (without a baseline: every entry of the copy the file
    /// does not have). Kept under keep-own, gone under mirror.
    pub own_entry_ids: Vec<String>,
    /// The copy's entries the file removed: in the baseline, not in the file. Gone under both choices.
    pub removed_entry_ids: Vec<String>,
    /// Collections created here (the copy's ids): kept, with every membership in them, under keep-own.
    pub here_collection_ids: Vec<String>,
    /// The copy's collections the file removed (the copy's ids): gone under both choices, except under keep-own one that holds one of the
    /// copy's own entries.
    pub removed_collection_ids: Vec<String>,
    /// Source collection id → the copy's id, for every collection of the file (the new baseline's mapping).
    pub collections: IndexMap<String, String>,
    pub source_lineage_id: Option<String>,
    pub exported_at: Option<String>,
    pub counts: KnowledgeGraphUpdatePlanCounts,
}

/// What a preview keeps between the upload and the update.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeldKnowledgeGraphUpdate {
    pub preview_id: String,
    pub graph_id: String,
    /// The unpacked file (a `graphs/.transfer-…` directory), already with the copy's collection ids.
    pub dir: String,
    pub plan: KnowledgeGraphUpdatePlan,
    /// The copy's baseline when the preview was made (`None`: none).
    pub baseline: Option<KnowledgeGraphBaselineRecord>,
    /// Ms since the epoch.
    pub expires_at: i64,
}
