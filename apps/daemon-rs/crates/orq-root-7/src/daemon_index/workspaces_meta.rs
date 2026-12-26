//! The workspaces and projects on disk, and their metadata side-table (workspaces.json).
#![allow(dead_code)] // until the bodies that call these land
use orq_api_5::api_pkg::{ProjectSummary, WorkspaceSummary};
use orq_config_3::config_pkg::WorkspacesConfig;
use rt::Result;

/// Resolve `target` and verify it is `root` itself or strictly inside it (after following symlinks). The realpath when safe, else `None`:
/// the destructive delete endpoints reject path traversal and symlink escapes with it.
pub(super) async fn resolve_within_workspaces(target: &str, root: &str) -> Option<String> {
    let _ = (target, root);
    todo!()
}

/// The visible directories of `path`, sorted; none when it is missing.
pub(super) async fn list_directories(path: &str) -> Result<Vec<String>> {
    let _ = path;
    todo!()
}

pub(super) async fn list_workspaces(workspaces_dir: &str, meta_file: &str) -> Result<Vec<WorkspaceSummary>> {
    let _ = (workspaces_dir, meta_file);
    todo!()
}

pub(super) async fn list_projects(workspaces_dir: &str, workspace: &str, meta_file: &str) -> Result<Vec<ProjectSummary>> {
    let _ = (workspaces_dir, workspace, meta_file);
    todo!()
}

/// Tolerant read for the read-only paths: a missing or unreadable file is an empty side-table. Never the basis of a write
/// (see [`mutate_workspaces_meta`]).
pub(super) async fn read_workspaces_meta(file: &str) -> WorkspacesConfig {
    let _ = file;
    todo!()
}

/// Run `mutate` against a freshly read workspaces.json and persist the result, all such mutations serialized on both transports. A corrupt
/// file fails instead of being replaced by an empty side-table, and a mutation that changed nothing writes nothing.
pub(super) async fn mutate_workspaces_meta<T: Clone + 'static>(file: &str, mutate: impl FnOnce(&mut WorkspacesConfig) -> T + 'static) -> Result<T> {
    let _ = file;
    drop(mutate);
    todo!()
}

/// Drop a project name from its workspace's archived ones, on delete and on (re)create: a directory that takes a name left over in the
/// archive list must never come back invisible.
pub(super) async fn prune_archived_project(meta_file: &str, workspace: &str, project: &str) -> Result<()> {
    let _ = (meta_file, workspace, project);
    todo!()
}
