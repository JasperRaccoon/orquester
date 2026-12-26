//! Port of apps/daemon/src/agent-profile/infra/markdown-items.ts
//!
//! The markdown items all four agents share the shape of: skills (`<root>/<name>/SKILL.md` plus the skill's other files) and slash commands
//! (`<root>/<name>.md`, optionally one folder level deep). The readers are tolerant (one bad file is an `error` on its entry, never a failed
//! scan) and the writers go through `fs_write` (backup, realpath, verify) with the frontmatter merged into what is on disk.
use super::backups::BackupStore;
use super::frontmatter::{Frontmatter, FrontmatterYaml, frontmatter_from_json};
use super::fs_write::{ProfileWriteOptions, ProfileWriteResult};
use orq_api_5::api_pkg::MarkdownDocumentDraft;
use std::rc::Rc;

pub const SKILL_FILE: &str = "SKILL.md";
/// Most other files `read_skill_files` lists.
const SKILL_FILES_MAX: usize = 500;
/// Directories `read_skill_files` never descends into.
const SKILL_FILES_SKIP_DIRS: &[&str] = &["node_modules", ".git"];

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ScannedSkill {
    /// The directory name: the skill's name as the agent loads it.
    pub name: String,
    /// `<root>/<name>` as listed (not resolved: a symlinked skill keeps its link path).
    pub dir: String,
    /// `<dir>/SKILL.md`.
    pub skill_file: String,
    /// Empty when there is none or it could not be parsed.
    pub frontmatter: Frontmatter,
    /// The frontmatter's `description`, trimmed, when it is a non-empty string.
    pub description: Option<String>,
    /// The directory entry is a symlink (the host symlinks shared skills in).
    pub is_symlink: bool,
    /// Why the skill could not be read: a broken symlink, an unreadable or unparseable `SKILL.md`.
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ScannedCommand {
    /// `review`, or `git/pr` for a command one folder deep.
    pub name: String,
    pub file: String,
    pub frontmatter: Frontmatter,
    pub description: Option<String>,
    pub is_symlink: bool,
    pub error: Option<String>,
}

/// The skills directly under `root`: every child directory holding a `SKILL.md`, symlinked ones followed (and marked). A broken symlink is
/// listed with an `error` so it can still be seen and deleted; a directory without `SKILL.md` is not a skill and is left out. Hidden entries
/// (`.system`, …) are skipped. A missing root answers an empty list.
pub async fn scan_skills(root: &str) -> rt::Result<Vec<ScannedSkill>> {
    todo!()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanCommandsOptions {
    pub nested: bool,
}

/// The commands under `root`: every visible `*.md` file (symlinks followed), and with `nested` every `*.md` one folder level down, named
/// `folder/file`. An unparseable frontmatter is an `error` on its entry. A missing root answers an empty list.
pub async fn scan_commands(root: &str, options: ScanCommandsOptions) -> rt::Result<Vec<ScannedCommand>> {
    todo!()
}

/// The skill's files other than its top-level `SKILL.md`, as `/`-separated paths relative to `dir`, sorted. Symlinks inside are listed, never
/// followed; `node_modules` and `.git` are skipped; at most `SKILL_FILES_MAX`.
pub async fn read_skill_files(dir: &str) -> rt::Result<Vec<String>> {
    todo!()
}

/// What [`write_skill`] and [`write_command`] write: TS passes a `MarkdownDocumentDraft`, whose frontmatter there may also hold what a YAML
/// parse gave (a date). Converts from the wire draft.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct MarkdownItemDraft {
    pub name: String,
    pub frontmatter: Frontmatter,
    pub body: String,
}
impl From<&MarkdownDocumentDraft> for MarkdownItemDraft {
    fn from(draft: &MarkdownDocumentDraft) -> Self {
        Self { name: draft.name.clone(), frontmatter: frontmatter_from_json(&draft.frontmatter), body: draft.body.clone() }
    }
}
impl From<MarkdownDocumentDraft> for MarkdownItemDraft {
    fn from(draft: MarkdownDocumentDraft) -> Self {
        Self { frontmatter: frontmatter_from_json(&draft.frontmatter), name: draft.name, body: draft.body }
    }
}

#[derive(Clone)]
pub struct MarkdownWriteOptions {
    /// See `FrontmatterYamlOptions`.
    pub yaml: Option<FrontmatterYaml>,
    pub backups: Rc<dyn BackupStore>,
    pub agent: String,
    /// Merge the draft's frontmatter into the file on disk (default): keys the draft does not mention survive, `null` removes one. `false`
    /// writes the draft's frontmatter alone (a create that replaces).
    pub merge_existing: Option<bool>,
}
impl MarkdownWriteOptions {
    /// `{ backups, agent }`.
    pub fn new(backups: Rc<dyn BackupStore>, agent: impl Into<String>) -> Self {
        Self { yaml: None, backups, agent: agent.into(), merge_existing: None }
    }
    /// `{ ...this, mergeExisting }`.
    pub fn with_merge_existing(mut self, merge_existing: bool) -> Self {
        self.merge_existing = Some(merge_existing);
        self
    }
    /// `{ ...this, yaml }`.
    pub fn with_yaml(mut self, yaml: FrontmatterYaml) -> Self {
        self.yaml = Some(yaml);
        self
    }
}
/// `{ ...writeOptions }`: the writers use no `default_mode`.
impl From<&ProfileWriteOptions> for MarkdownWriteOptions {
    fn from(options: &ProfileWriteOptions) -> Self {
        Self::new(options.backups.clone(), options.agent.clone())
    }
}

/// Writes `<root>/<draft.name>/SKILL.md` (creating the directory). The name must be a valid skill name; the frontmatter's `name` is always set
/// to it (every agent requires the two to match) and comes first in a new file. Other files of the skill are left alone. Fails with
/// `CONFIG_UNREADABLE` when merging into a `SKILL.md` that does not parse.
pub async fn write_skill(root: &str, draft: impl Into<MarkdownItemDraft>, options: &MarkdownWriteOptions) -> rt::Result<ProfileWriteResult> {
    todo!()
}

/// Writes `<root>/<draft.name>.md`; `git/pr` lands in `<root>/git/pr.md`. The name must be a valid command name. Fails with
/// `CONFIG_UNREADABLE` when merging into a file that does not parse.
pub async fn write_command(root: &str, draft: impl Into<MarkdownItemDraft>, options: &MarkdownWriteOptions) -> rt::Result<ProfileWriteResult> {
    todo!()
}
