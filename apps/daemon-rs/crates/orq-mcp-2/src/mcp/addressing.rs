//! Port of apps/daemon/src/mcp/addressing.ts
//!
//! A `caller` here is `Option<&ThreadCaller>`: only a chat's `box_paths` and `cwd` count, and an external caller (`None`, what
//! `ToolCaller::thread()` gives) reads paths exactly as TS's absent caller does.
use orq_api_5::api_pkg::{BoxPathMap, box_to_host_path, host_to_box_path};
use orq_config_3::config_pkg::fs::{FsSandboxError, assert_inside_fs_root};
use orq_config_3::config_pkg::is_valid_name;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text};
use orq_mcp_1::mcp::todo_tools::is_directory;
use orq_mcp_catalog_1::mcp::catalog::contract::{ScopeContext, ThreadCaller};
use rt::path::{basename, is_absolute, join, relative, resolve, win32};
use rt::{path, re, str16};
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

/// `<workspacesDir>/<ws>/<name>[/…]` → names; anything else → nulls.
pub fn project_names_for(project_path: &str, workspaces_dir: &str) -> ProjectRef {
    let none = || ProjectRef { workspace: None, name: None, path: project_path.to_owned() };
    let rel = relative(workspaces_dir, project_path);
    if is_not_below(&rel) {
        return none();
    }
    match first_two(&rel) {
        (workspace, name) if workspace.is_empty() || name.is_empty() => none(),
        (workspace, name) => ProjectRef { workspace: Some(workspace.to_owned()), name: Some(name.to_owned()), path: project_path.to_owned() },
    }
}

/// `!rel || rel.startsWith("..") || isAbsolute(rel)`: the root itself, or outside it (or an entry of it named `..something`).
fn is_not_below(rel: &str) -> bool {
    rel.is_empty() || rel.starts_with("..") || is_absolute(rel)
}

/// `const [workspace, name] = rel.split(sep)`; "" for a missing one, which no caller takes for a name.
fn first_two(rel: &str) -> (&str, &str) {
    let mut parts = rel.split('/');
    (parts.next().unwrap_or(""), parts.next().unwrap_or(""))
}

/// Why a directory [`project_names_for`] names nothing in is not a project: it is the root, one workspace, or outside the root.
fn not_a_project(raw: &str, rel: &str) -> String {
    if rel.is_empty() {
        return format!("\"{raw}\" is the workspaces root, not a project.");
    }
    if rel.starts_with("..") || is_absolute(rel) {
        return format!("\"{raw}\" is not inside a workspace.");
    }
    format!("\"{raw}\" is a workspace, not a project.")
}

/// Resolve a `project` argument: an absolute path inside the sandbox, or `"<workspace>/<project>"`. The canonical path is the
/// plain joined path (names) or `path.resolve(input)` (path), the exact string the GUI uses. A box chat's own absolute
/// spelling (`C:\orq\…`, `\orq\…`, Git Bash's `/c/orq/…`: never a name pair) is its host path first ([`caller_host_path`]). Every refusal is a
/// `ToolError`; both names are set in the answer.
pub async fn resolve_project(api: &(impl AddressingRoots + ?Sized), input: &str, caller: Option<&ThreadCaller>) -> rt::Result<ProjectRef> {
    let not_found = |message: String| Err(ToolError::new("PROJECT_NOT_FOUND", message).into());
    let raw = str16::trim(input);
    if raw.is_empty() {
        return not_found("project is required: an absolute path or \"<workspace>/<project>\".".into());
    }
    let boxed = caller.filter(|caller| caller.box_paths.is_some() && win32::is_absolute(raw));
    let path = if let Some(caller) = boxed {
        resolve(&[&caller_host_path(Some(caller), raw, if caller.cwd.is_empty() { "/" } else { &caller.cwd })?])
    } else if is_absolute(raw) {
        resolve(&[raw])
    } else {
        match raw.split('/').collect::<Vec<_>>()[..] {
            [workspace, name] if is_valid_name(workspace) && is_valid_name(name) => join(&[&api.workspaces_dir(), workspace, name]),
            _ => return not_found(format!("\"{raw}\" is not a \"<workspace>/<project>\" name pair or an absolute path.")),
        }
    };
    if let Err(error) = assert_inside_fs_root(&api.fs_root(), &path).await {
        if error.is::<FsSandboxError>() {
            return Err(ToolError::new("PATH_NOT_ALLOWED", "Path is not allowed (outside the sandbox).").into());
        }
        return not_found(format!("No project at \"{raw}\"."));
    }
    if !is_directory(&path).await {
        return not_found(format!("No project directory at \"{raw}\". Use list_projects."));
    }
    let names = project_names_for(&path, &api.workspaces_dir());
    let (Some(workspace), Some(name)) = (&names.workspace, &names.name) else {
        let why = not_a_project(raw, &relative(&api.workspaces_dir(), &path));
        return not_found(format!("{why} Pass \"<workspace>/<project>\" (list_projects names them)."));
    };
    // A project is exactly `<workspacesDir>/<ws>/<name>`: a deeper directory would hand the daemon a project path that no
    // session carries.
    if path != join(&[&api.workspaces_dir(), workspace, name]) {
        return not_found(format!("\"{raw}\" is inside project {workspace}/{name}; pass the project itself."));
    }
    Ok(names)
}

/// The chat caller's own project as `<workspace>/<project>`, or `None` (external, or a chat with no project).
pub fn own_project_name(caller: Option<&ThreadCaller>) -> Option<String> {
    let caller = caller.filter(|caller| !caller.project_path.is_empty() && !caller.workspace.is_empty())?;
    Some(format!("{}/{}", caller.workspace, basename(&caller.project_path)))
}

/// The project a call reads: the named one, else the chat caller's own (by the plain `<workspaces_dir>/<ws>/<name>` the GUI records
/// under: the caller's own path is canonical); an external caller must name one.
pub async fn named_or_own_project(project: Option<&str>, ctx: &ScopeContext) -> rt::Result<ProjectRef> {
    let caller = ctx.caller.thread();
    if let Some(project) = project.map(str::to_owned).or_else(|| own_project_name(caller)) {
        return resolve_project(&*ctx.api, &project, caller).await;
    }
    Err(match caller {
        Some(_) => ToolError::new("PROJECT_NOT_FOUND", "This chat has no project: pass project (list_projects)."),
        None => ToolError::new("INVALID_ARGUMENT", "project is required: an absolute path or \"<workspace>/<project>\"."),
    }
    .into())
}

// Canonical projects, workspaces and path classification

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
    /// Where a target lies relative to the caller's own project. `mcp/gate/policy.rs` re-exports it.
    pub enum TargetClass { Own = "own", SameWorkspace = "same-workspace", OtherWorkspace = "other-workspace" }
}

/// Where `target` lies relative to the caller's own project (`None`: the caller has none, every target is "other"): the gate's
/// target classes. Pure, so catalog tools that must show data as the gate would classify it use this one rule too.
pub fn classify_target(own: Option<&CanonicalProject>, target: &CanonicalProject) -> TargetClass {
    let Some(own) = own else { return TargetClass::OtherWorkspace };
    if target.canonical == own.canonical {
        return TargetClass::Own;
    }
    if target.workspace == own.workspace { TargetClass::SameWorkspace } else { TargetClass::OtherWorkspace }
}

/// A path as the daemon COMPARES it: realpath inside the sandbox, else resolved. A comparison key only, never a containment
/// check (its fallback is lexical): use [`real_path_in_sandbox`].
pub async fn canonical_path(api: &(impl AddressingRoots + ?Sized), path: &str) -> String {
    assert_inside_fs_root(&api.fs_root(), path).await.unwrap_or_else(|_| resolve(&[path]))
}

/// A path's realpath when it lies inside the sandbox (`assert_inside_fs_root`: symlinks resolved, the deepest existing ancestor
/// checked), else `None`. THE containment check: unlike [`canonical_path`] it never falls back to the lexical path.
pub async fn real_path_in_sandbox(api: &(impl AddressingRoots + ?Sized), path: &str) -> Option<String> {
    assert_inside_fs_root(&api.fs_root(), path).await.ok()
}

/// The workspaces root, canonical (it may itself be reached through a symlink).
async fn canonical_workspaces_dir(api: &(impl AddressingRoots + ?Sized)) -> String {
    canonical_path(api, &api.workspaces_dir()).await
}

/// The project `project_path` is, canonical, or `None` when it is not exactly `<workspacesDir>/<ws>/<project>` (the root, a
/// workspace, anything deeper or outside) or no longer exists as a directory (a removed project or workspace is
/// `PROJECT_NOT_FOUND`).
pub async fn canonical_project(api: &(impl AddressingRoots + ?Sized), project_path: &str) -> Option<CanonicalProject> {
    if project_path.is_empty() {
        return None;
    }
    // Containment: the project's REAL path must lie inside the sandbox, never the lexical fallback of `canonical_path`, which would
    // take a project directory that is a symlink out of it for a project.
    let (canonical, root) = futures::join!(real_path_in_sandbox(api, project_path), canonical_workspaces_dir(api));
    let canonical = canonical?;
    let rel = relative(&root, &canonical);
    if is_not_below(&rel) {
        return None;
    }
    let (workspace, name) = match rel.split('/').collect::<Vec<_>>()[..] {
        [workspace, name] if is_valid_name(workspace) && is_valid_name(name) => (workspace, name),
        _ => return None,
    };
    if !is_directory(&canonical).await {
        return None;
    }
    Some(CanonicalProject { canonical: join(&[&root, workspace, name]), workspace: workspace.to_owned(), name: name.to_owned() })
}

/// The host path a caller means by a path argument; a relative one is taken from `base` (an absolute host path). A chat whose CLI
/// runs in a Windows box (`box_paths`) spells paths as the box does (`C:\orq\…`, `build\out.zip`, either slash, any drive-letter
/// case, or Git Bash's `/c/orq/…`) and those are mapped back to the host path; any other POSIX absolute path stays a host path.
/// One outside the box's view of the host (another drive, `C:\Users\…`, a share) is refused (`PERMISSION_DENIED`), never re-read
/// as something else. Without a map: POSIX, as always (a backslash is a filename character, an absolute path is returned as
/// given). Containment stays the caller's check, after realpath.
pub fn caller_host_path(caller: Option<&ThreadCaller>, path: &str, base: &str) -> rt::Result<String> {
    let Some((map, prefix)) = caller.and_then(|caller| caller.box_paths.as_ref()).and_then(|map| match map {
        BoxPathMap::Identity => None,
        BoxPathMap::WindowsPrefix { prefix } => Some((map, prefix)),
    }) else {
        return Ok(if is_absolute(path) { path.to_owned() } else { resolve(&[base, path]) });
    };
    // Git Bash (the Windows CLIs' shell) and Cygwin spell `C:\orq\…` as `/c/orq/…` and `/cygdrive/c/orq/…`.
    let msys = re!(r"^\/(?:cygdrive\/)?([a-zA-Z])(?=\/|$)(.*)$").exec(path);
    if msys.is_none() && path.starts_with('/') {
        return Ok(path.to_owned());
    }
    let box_path = match &msys {
        None => path.to_owned(),
        Some(msys) => format!("{}:{}", msys.str(1), if msys.str(2).is_empty() { "\\" } else { msys.str(2) }),
    };
    let boxed_base = host_to_box_path(map, &resolve(&[base]))?;
    let Some(host) = box_to_host_path(map, &win32::resolve(&[&boxed_base, &box_path])) else {
        let shown = clip_text(path, MAX_ECHO_CHARS);
        let message = format!("\"{shown}\" is outside {prefix}, where this box sees the host's files: paths must lie inside a project.");
        return Err(ToolError::new("PERMISSION_DENIED", message).into());
    };
    Ok(path::normalize(&host))
}

/// Where a filesystem path a chat caller passes lies: inside a project directory (`<workspacesDir>/<ws>/<project>[/…]`,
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
    let resolved = if is_absolute(raw_path) { resolve(&[raw_path]) } else { resolve(&[if cwd.is_empty() { "/" } else { cwd }, raw_path]) };
    let Ok(real) = assert_inside_fs_root(&api.fs_root(), &resolved).await else { return PathClass::Outside { path: resolved } };
    let root = canonical_workspaces_dir(api).await;
    let rel = relative(&root, &real);
    if is_not_below(&rel) {
        return PathClass::Outside { path: real };
    }
    let (workspace, name) = first_two(&rel);
    if !is_valid_name(workspace) || !is_valid_name(name) {
        return PathClass::Outside { path: real };
    }
    // A project is a DIRECTORY: a file beside the projects (`<ws>/notes.txt`) is no project.
    let canonical = join(&[&root, workspace, name]);
    if !is_directory(&canonical).await {
        return PathClass::Outside { path: real };
    }
    PathClass::Project { project: CanonicalProject { canonical, workspace: workspace.to_owned(), name: name.to_owned() }, path: real }
}

#[cfg(test)]
#[path = "addressing_test.rs"]
mod addressing_test;
