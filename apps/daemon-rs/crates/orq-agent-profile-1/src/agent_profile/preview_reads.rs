//! Port of apps/daemon/src/agent-profile/preview-reads.ts
//!
//! The filesystem half of the approval-card reads: a directory's files in full with their SHA-256 and flags, a git checkout's commit, and
//! what a plugin directory ships.
//!
//! - Symlinks inside a tree are never followed: listed with their target text, flagged.
//! - A file is `text` when it is valid UTF-8 without NUL; `executable` when it has an exec bit, starts with `#!`, or carries ELF / Mach-O /
//!   PE magic (its text, if any, is still shown); anything else is `binary` (listed with size and hash only).
//! - Caps: [`PREVIEW_TREE_MAX_FILES`] files and [`PREVIEW_TREE_MAX_BYTES`] bytes of text; past either the tree is `complete: false` and the
//!   card refuses (`PREVIEW_TOO_LARGE`) rather than show part of it. `.git` is skipped.
use orq_api_5::api_pkg::agent_profile::{ProfilePluginProvides, ProfilePreviewTree};

const PREVIEW_TREE_MAX_FILES: usize = 2_000;
/// Above the card's 1 MiB full-preview cap: a tree this large could never be shown anyway.
const PREVIEW_TREE_MAX_BYTES: i64 = 2 * 1024 * 1024;

/// Every file under `root` (a directory, or one file), sorted by path. `root` itself may be a symlink (a shared skills dir); nothing below
/// it is followed.
pub async fn read_preview_tree(root: &str) -> rt::Result<ProfilePreviewTree> {
    todo!()
}

/// The commit a git checkout is at, read from `.git` without running git (a worktree's `.git` file, a symbolic `HEAD`, loose and packed
/// refs); `None` when `dir` is not a checkout or cannot be read.
pub async fn read_git_commit(dir: &str) -> Option<String> {
    todo!()
}

/// What a plugin ships, from its files (Claude's layout, which Codex and Grok plugins share): `skills/<n>/SKILL.md`, `commands/**.md`,
/// `agents/*.md`, `hooks/hooks.json`, `.mcp.json`, and the manifest's `hooks` / `mcpServers`: inline objects, or path strings (one or a
/// list) naming files inside the plugin. Every file is listed in the tree anyway; this is the summary the card leads with.
pub fn plugin_provides_of(tree: &ProfilePreviewTree) -> ProfilePluginProvides {
    todo!()
}

/// What [`read_installed_plugin`] returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPluginRead {
    pub tree: ProfilePreviewTree,
    pub provides: ProfilePluginProvides,
    /// Why the files cannot be read; `tree` is then empty and `complete`.
    pub unreadable: Option<String>,
}

/// An installed plugin's files and what it ships. `path` is the plugin's install directory as the agent reports it: a plugin root (Claude's
/// versioned `installPath`), or (Codex) the unversioned `plugins/cache/<marketplace>/<name>` whose children are its installed versions. Then
/// the version the agent reports is read, else the only child, else every child (each under `<version>/`). A version directory that is a
/// symlink is followed only when its realpath stays inside the plugin cache. An unreadable plugin is never an error: a missing cache, a
/// permission error or a symlink leading out is `unreadable` (empty files), and enabling such a plugin still cards.
pub async fn read_installed_plugin(path: &str, version: Option<&str>) -> InstalledPluginRead {
    todo!()
}

/// The ONE directory holding an installed plugin's files (Agent Profiles copy it into a profile): `path` itself when it is a plugin root or
/// has no version directories, else (Codex's unversioned `plugins/cache/<marketplace>/<name>`) the version the agent reports, else its only
/// version. A realpath; a version reached through a symlink must stay inside the plugin cache. Fails with a plain `Error` saying why there is
/// no single directory.
pub async fn installed_plugin_root(path: &str, version: Option<&str>) -> rt::Result<String> {
    todo!()
}
