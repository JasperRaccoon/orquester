//! Port of apps/daemon/src/mcp/addressing.ts
//!
//! A `caller` here is `Option<&ThreadCaller>`: only a chat's `box_paths` and `cwd` count, and an external caller (`None`, what
//! `ToolCaller::thread()` gives) reads paths exactly as TS's absent caller does.
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_catalog_1::mcp::catalog::contract::ThreadCaller;
use serde::{Deserialize, Serialize};

/// `{ fsRoot, workspacesDir }`: the part of [`DaemonApi`] the addressing rules read, at every use (it follows a daemon config
/// change). Every `DaemonApi` is one (pass `&*ctx.api`); [`FixedRoots`] is a plain object.
pub trait AddressingRoots {
    /// The sandbox root.
    fn fs_root(&self) -> String;
    /// The workspaces root.
    fn workspaces_dir(&self) -> String;
}

impl<T: DaemonApi + ?Sized> AddressingRoots for T {
    fn fs_root(&self) -> String {
        DaemonApi::fs_root(self)
    }
    fn workspaces_dir(&self) -> String {
        DaemonApi::workspaces_dir(self)
    }
}

/// [`AddressingRoots`] that never change.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FixedRoots {
    pub fs_root: String,
    pub workspaces_dir: String,
}

impl AddressingRoots for FixedRoots {
    fn fs_root(&self) -> String {
        self.fs_root.clone()
    }
    fn workspaces_dir(&self) -> String {
        self.workspaces_dir.clone()
    }
}

/// A project as the tools show it; the names are null for a path that is no project's.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRef {
    pub workspace: Option<String>,
    pub name: Option<String>,
    pub path: String,
}

/// `<workspacesDir>/<ws>/<name>[/…]` → names; anything else → nulls (spec §5).
pub fn project_names_for(project_path: &str, workspaces_dir: &str) -> ProjectRef {
    todo!("{project_path} {workspaces_dir}")
}

/// Resolve a `project` argument: an absolute path inside the sandbox, or `"<workspace>/<project>"`. The canonical path is the
/// plain joined path (names) or `path.resolve(input)` (path), the exact string the GUI uses. A Windows box chat's own absolute
/// spelling (`C:\orq\…`, `\orq\…`: never a name pair) is its host path first ([`caller_host_path`]). Every refusal is a
/// `ToolError`; both names are set in the answer.
pub async fn resolve_project(api: &(impl AddressingRoots + ?Sized), input: &str, caller: Option<&ThreadCaller>) -> rt::Result<ProjectRef> {
    todo!("{} {input} {}", api.fs_root(), caller.is_some())
}

// Canonical projects, workspaces and path classification (unified MCP design 2026-10-15 §5.1)

/// A project as the gate compares it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanonicalProject {
    /// Realpath inside the sandbox, else `path.resolve`: the form two spellings of one project share.
    pub canonical: String,
    /// `<workspace>` under the (canonical) workspaces root.
    pub workspace: String,
    /// `<project>` under its workspace.
    pub name: String,
}

rt::string_enum! {
    /// Where a target lies relative to the caller's own project (§5.2). `mcp/gate/policy.rs` re-exports it.
    pub enum TargetClass { Own = "own", SameWorkspace = "same-workspace", OtherWorkspace = "other-workspace" }
}

/// What [`classify_target`] compares: a [`CanonicalProject`], or `{ canonical, workspace }` alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetRef<'a> {
    pub canonical: &'a str,
    pub workspace: &'a str,
}

impl<'a> From<&'a CanonicalProject> for TargetRef<'a> {
    fn from(project: &'a CanonicalProject) -> Self {
        Self { canonical: &project.canonical, workspace: &project.workspace }
    }
}

/// Where `target` lies relative to the caller's own project (`None`: the caller has none, every target is "other"): the gate's
/// target classes (§5.2). Pure, so catalog tools that must show data as the gate would classify it use this one rule too.
pub fn classify_target<'a>(own: Option<&CanonicalProject>, target: impl Into<TargetRef<'a>>) -> TargetClass {
    todo!("{own:?} {:?}", target.into())
}

/// A path as the daemon COMPARES it: realpath inside the sandbox, else resolved. A comparison key only, never a containment
/// check (its fallback is lexical): use [`real_path_in_sandbox`].
pub async fn canonical_path(api: &(impl AddressingRoots + ?Sized), path: &str) -> String {
    todo!("{} {path}", api.fs_root())
}

/// A path's realpath when it lies inside the sandbox (`assert_inside_fs_root`: symlinks resolved, the deepest existing ancestor
/// checked), else `None`. THE containment check: unlike [`canonical_path`] it never falls back to the lexical path.
pub async fn real_path_in_sandbox(api: &(impl AddressingRoots + ?Sized), path: &str) -> Option<String> {
    todo!("{} {path}", api.fs_root())
}

/// The project `project_path` is, canonical, or `None` when it is not exactly `<workspacesDir>/<ws>/<project>` (the root, a
/// workspace, anything deeper or outside) or no longer exists as a directory (a removed project or workspace is
/// `PROJECT_NOT_FOUND`, §13).
pub async fn canonical_project(api: &(impl AddressingRoots + ?Sized), project_path: &str) -> Option<CanonicalProject> {
    todo!("{} {project_path}", api.fs_root())
}

/// The workspace a project path lies in ("" when it is no project).
pub async fn workspace_of_project(api: &(impl AddressingRoots + ?Sized), project_path: &str) -> String {
    todo!("{} {project_path}", api.fs_root())
}

/// The host path a caller means by a path argument; a relative one is taken from `base` (an absolute host path). A chat whose CLI
/// runs in a Windows box (`box_paths`) spells paths as the box does (`C:\orq\…`, `build\out.zip`, either slash, any drive-letter
/// case, or Git Bash's `/c/orq/…`) and those are mapped back to the host path; any other POSIX absolute path stays a host path.
/// One outside the box's view of the host (another drive, `C:\Users\…`, a share) is refused (`PERMISSION_DENIED`), never re-read
/// as something else. Without a map: POSIX, as always (a backslash is a filename character, an absolute path is returned as
/// given). Containment stays the caller's check, after realpath.
pub fn caller_host_path(caller: Option<&ThreadCaller>, path: &str, base: &str) -> rt::Result<String> {
    todo!("{} {path} {base}", caller.is_some())
}

/// Where a filesystem path a chat caller passes lies (ruling S6): inside a project directory (`<workspacesDir>/<ws>/<project>[/…]`,
/// the project directory itself included) → that project; anything else (outside the sandbox, the workspaces root, a workspace
/// directory itself, a file directly in the root or in a workspace, a project directory that does not exist) is `Outside`, which
/// the gate refuses (never "unclassified").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum PathClass {
    Project { project: CanonicalProject, path: String },
    Outside { path: String },
}

/// Classify a path as [`PathClass`] says. A relative path is taken from `cwd`. Symlinks are resolved first, so a link inside a
/// project that points elsewhere classifies by its target.
pub async fn classify_path(api: &(impl AddressingRoots + ?Sized), raw_path: &str, cwd: &str) -> PathClass {
    todo!("{} {raw_path} {cwd}", api.fs_root())
}
