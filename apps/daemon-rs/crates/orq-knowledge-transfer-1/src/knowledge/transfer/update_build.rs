//! Port of apps/daemon/src/knowledge/transfer/update-build.ts
//!
//! Knowledge Graph plugin: building an updated copy (update-from-file spec, "Keep their own", "Mirror"): the unpacked file, made into the
//! copy's new graph directory, in place. The service then swaps it with the copy's directory (`graphs.rs`) and writes the record.
use super::update_plan::KnowledgeGraphUpdatePlan;
use orq_api_5::api_pkg::KnowledgeGraphUpdateMode;
use rt::Result;
use rt::date::Date;

/// Options of [`build_updated_graph`].
#[derive(Clone, Debug)]
pub struct BuildUpdatedGraphOptions {
    pub appdir: String,
    /// The copy's graph directory (read only: the copy stays as it is until the swap).
    pub copy_dir: String,
    /// The unpacked file (`unpack_graph_file` with the copy's collection ids): made into the new directory in place.
    pub dir: String,
    pub plan: KnowledgeGraphUpdatePlan,
    pub mode: KnowledgeGraphUpdateMode,
    pub now: Date,
}

/// What [`build_updated_graph`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BuiltUpdatedGraph {
    /// How many entries it left to be linked.
    pub linking: i64,
}

/// Makes `dir` the copy's new graph directory, without its record (`graph.json`, the service's):
/// - both choices: the new baseline (`baseline_of`, over the file's entries as they now are in `dir`, with the plan's collections mapping,
///   lineage id and export date);
/// - keep-own: the copy's own entries copied in unchanged but `Pending` (and listed pending in `state.json`), the collections created here and
///   the removed ones that hold an own entry added to `collections.json`, every file entry's memberships in those collections carried over
///   from the copy, and the merges undone in the copy kept undone in `concept-merges.json`;
/// - mirror: nothing more.
pub async fn build_updated_graph(options: BuildUpdatedGraphOptions) -> Result<BuiltUpdatedGraph> {
    todo!()
}
