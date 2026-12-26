//! Port of apps/daemon/src/knowledge/transfer/update-preview.ts
//!
//! Knowledge Graph plugin: an update's preview (update-from-file spec, "The comparison"): what a newer graph file changes in a copy and what
//! was changed in the copy, per choice, and the plan the update applies (`update_plan.rs`).
//!
//! Every entry id falls in one row of the spec's table: in the file only (new in the file, or with a baseline that has it, deleted here), in
//! both (changed in the file, here, or both, by fingerprint against the baseline; `Unknown` without one), in the copy only (removed in the
//! file when the baseline has it, else the copy's own). Lists carry at most `KNOWLEDGE_GRAPH_UPDATE_LIST_MAX` items by title; body diffs are
//! computed for the listed items only.
use super::graph_file::{CollectionIdFor, GraphFileCollectionName, UnpackedGraphFile};
use super::update_plan::KnowledgeGraphUpdatePlan;
use orq_api_5::api_pkg::{KnowledgeGraphUpdatePreview, KnowledgeProfileRef};
use orq_config_3::config_pkg::KnowledgeGraphBaselineRecord;
use rt::Result;
use std::rc::Rc;

/// The id a file's collection takes when the file is unpacked for an update of a copy (`UnpackGraphFileOptions::collection_id_for`): with a
/// baseline, the copy's id the baseline maps the source id to, while the copy still has that collection; without one, the copy's collection
/// of the same name (case-insensitive, trimmed); else `None` (a new id is minted: a collection the file adds). `copy_collections`: the copy's
/// collections now.
pub fn collection_id_for_copy(baseline: Option<&KnowledgeGraphBaselineRecord>, copy_collections: &[GraphFileCollectionName]) -> CollectionIdFor {
    todo!()
}

/// Options of [`compute_update_preview`].
#[derive(Clone)]
pub struct ComputeUpdatePreviewOptions {
    pub appdir: String,
    /// The copy's graph directory (read only).
    pub copy_dir: String,
    /// The file, unpacked with [`collection_id_for_copy`] (read only).
    pub unpacked_dir: String,
    pub unpacked: UnpackedGraphFile,
    /// The copy's baseline; `None` for a copy without one (imported before updates).
    pub baseline: Option<KnowledgeGraphBaselineRecord>,
    /// The Agent Profiles that select a collection of the copy (by its id).
    pub profiles_for: Rc<dyn Fn(&str) -> Vec<KnowledgeProfileRef>>,
    /// The concepts the copy shows now.
    pub concepts_before: i64,
}

/// What [`compute_update_preview`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComputedUpdatePreview {
    /// TS `Omit<KnowledgeGraphUpdatePreview, "previewId" | "expiresAt" | "graph">`: those three are left at their defaults, and the service
    /// must set them.
    pub preview: KnowledgeGraphUpdatePreview,
    pub plan: KnowledgeGraphUpdatePlan,
}

/// The preview without what the service adds (`preview_id`, `expires_at`, `graph`), and the plan.
pub async fn compute_update_preview(options: ComputeUpdatePreviewOptions) -> Result<ComputedUpdatePreview> {
    todo!()
}
