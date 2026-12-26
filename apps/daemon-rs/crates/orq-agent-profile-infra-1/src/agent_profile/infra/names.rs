//! Port of apps/daemon/src/agent-profile/infra/names.ts
//!
//! Name and path guards (spec §4.5). Every name that becomes a file or directory name passes one of these before anything is written; a
//! refusal is a 400 the panel shows as it is.
use crate::agent_profile::adapters::types::KeepBothTaken;
use indexmap::IndexSet;
use orq_api_5::api_pkg::ProfileCopyableKind;

pub use orq_api_5::api_pkg::{is_valid_command_name, is_valid_mcp_server_name, is_valid_skill_name};

/// The first of `name-2`, `name-3`, … that is not `taken`.
pub fn unique_name(name: &str, taken: impl FnMut(&str) -> bool) -> String {
    todo!()
}

/// [`unique_name`] with an asynchronous check, whose failure is passed on.
pub async fn unique_name_async(name: &str, taken: impl AsyncFnMut(&str) -> rt::Result<bool>) -> rt::Result<String> {
    todo!()
}

/// `INVALID_NAME` unless `name` is a valid skill name (lowercase words joined by `-`, ≤ 64).
pub fn assert_skill_name(name: &str) -> rt::Result<()> {
    todo!()
}

/// `INVALID_NAME` unless `name` is a valid command path (`review` or `git/pr`).
pub fn assert_command_name(name: &str) -> rt::Result<()> {
    todo!()
}

/// `INVALID_NAME` unless `name` is a valid MCP server name (Grok's rule, the strictest).
pub fn assert_mcp_server_name(name: &str) -> rt::Result<()> {
    todo!()
}

/// `INVALID_NAME` unless `name` is safe as ONE path segment: not empty, no `/`, `\`, NUL or `..`, and no leading `.` (which would also
/// hide it from every scan). The last line of defence for any name that is joined onto a path.
pub fn assert_safe_segment(name: &str) -> rt::Result<()> {
    todo!()
}

/// Resolves `candidate_path` through every symlink (the deepest existing ancestor for a path that does not exist yet) and fails with
/// `INVALID_REQUEST` unless it lands inside `root`'s realpath. Answers the resolved path.
///
/// For paths that come from outside (an import tree, an upload, a scan ref). Do not use it on a skill directory the host symlinks elsewhere
/// on purpose: a name-derived path is guarded by [`assert_safe_segment`] instead.
pub async fn assert_inside(root: &str, candidate_path: &str) -> rt::Result<String> {
    todo!()
}

/// What [`keep_both_taken_sets`] answers: one mutable set per kind.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct KeepBothTakenSets {
    pub mcp: IndexSet<String>,
    pub skill: IndexSet<String>,
    pub command: IndexSet<String>,
}
impl KeepBothTakenSets {
    /// `sets[kind]`.
    pub fn get(&self, kind: ProfileCopyableKind) -> &IndexSet<String> {
        match kind {
            ProfileCopyableKind::Mcp => &self.mcp,
            ProfileCopyableKind::Skill => &self.skill,
            ProfileCopyableKind::Command => &self.command,
        }
    }
    /// `sets[kind]`, to add to.
    pub fn get_mut(&mut self, kind: ProfileCopyableKind) -> &mut IndexSet<String> {
        match kind {
            ProfileCopyableKind::Mcp => &mut self.mcp,
            ProfileCopyableKind::Skill => &mut self.skill,
            ProfileCopyableKind::Command => &mut self.command,
        }
    }
}

/// `keep_both_names`' claimed names as one mutable set per kind (each name a request is given joins its set).
pub fn keep_both_taken_sets(also_taken: Option<&KeepBothTaken>) -> KeepBothTakenSets {
    todo!()
}
