//! Port of apps/daemon/src/agent-profile/infra/markdown-items.ts
//!
//! The markdown items all four agents share the shape of: skills (`<root>/<name>/SKILL.md` plus the skill's other files) and slash commands
//! (`<root>/<name>.md`, optionally one folder level deep). The readers are tolerant (one bad file is an `error` on its entry, never a failed
//! scan) and the writers go through `fs_write` (backup, realpath, verify) with the frontmatter merged into what is on disk.
use super::backups::BackupStore;
use super::frontmatter::{
    Frontmatter, FrontmatterYaml, FrontmatterYamlOptions, frontmatter_from_json, merge_frontmatter, parse_markdown_document,
    serialize_markdown_document,
};
use super::fs_write::{ProfileWriteOptions, ProfileWriteResult, VerifiedWriteOptions, read_text_if_exists, write_profile_file_verified};
use super::names::{assert_command_name, assert_safe_segment, assert_skill_name};
use super::tree::is_missing;
use crate::agent_profile::errors::profile_errors;
use orq_api_5::api_pkg::MarkdownDocumentDraft;
use rt::fs::{self, Dirent, Stats};
use rt::{LocalBoxFuture, path, str16};
use std::rc::Rc;

pub const SKILL_FILE: &str = "SKILL.md";
/// Most other files `read_skill_files` lists.
const SKILL_FILES_MAX: usize = 500;
/// Directories `read_skill_files` never descends into.
const SKILL_FILES_SKIP_DIRS: &[&str] = &["node_modules", ".git"];

/// The lines of a text; the empty rest after a trailing newline is none.
pub fn line_count(text: &str) -> i64 {
    let newlines = text.matches('\n').count() as i64;
    if text.is_empty() || text.ends_with('\n') { newlines } else { newlines + 1 }
}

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

/// The frontmatter's `description`, trimmed, when it is a non-empty string.
pub fn frontmatter_description(frontmatter: &Frontmatter) -> Option<String> {
    let value = str16::trim(frontmatter.get("description")?.as_str()?);
    (!value.is_empty()).then(|| value.to_owned())
}

/// The directory's entries, sorted; none when it is missing or not a directory.
async fn entries(dir: &str) -> rt::Result<Vec<Dirent>> {
    match fs::readdir_types(dir).await {
        Ok(mut list) => {
            rt::sort::sort_by(&mut list, |a, b| rt::intl::locale_compare(&a.name, &b.name));
            Ok(list)
        }
        Err(error) if is_missing(&error) => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// `stat` through a symlink: `None` when the link is broken, the reason as text when the target cannot be looked at.
async fn follow(path: &str) -> Result<Option<Stats>, String> {
    match fs::stat(path).await {
        Ok(st) => Ok(Some(st)),
        Err(error) if is_missing(&error) || error.code() == Some("ELOOP") => Ok(None),
        Err(error) => Err(format!("{path}: {}", error.message())),
    }
}

async fn broken_symlink(path: &str) -> String {
    format!("Broken symlink to {}", fs::readlink(path).await.unwrap_or_else(|_| "?".to_owned()))
}

#[derive(Default)]
struct ReadDocument {
    frontmatter: Frontmatter,
    description: Option<String>,
    error: Option<String>,
}

async fn read_document(file: &str) -> ReadDocument {
    let parsed = match fs::read_file_to_string(file).await {
        Ok(text) => parse_markdown_document(&text, FrontmatterYamlOptions::default()),
        Err(error) => Err(error),
    };
    match parsed {
        Ok(document) => ReadDocument { description: frontmatter_description(&document.frontmatter), frontmatter: document.frontmatter, error: None },
        Err(error) => ReadDocument { error: Some(format!("{file}: {}", error.message())), ..Default::default() },
    }
}

/// The skills directly under `root`: every child directory holding a `SKILL.md`, symlinked ones followed (and marked). A broken symlink or a
/// directory the daemon may not enter is listed with an `error` so it can still be seen (and the link deleted); a directory without
/// `SKILL.md` is not a skill and is left out. Hidden entries (`.system`, …) are skipped. A missing root answers an empty list.
pub async fn scan_skills(root: &str) -> rt::Result<Vec<ScannedSkill>> {
    let mut skills = Vec::new();
    for dirent in entries(root).await? {
        if dirent.name.starts_with('.') {
            continue;
        }
        let dir = path::join(&[root, &dirent.name]);
        let skill_file = path::join(&[&dir, SKILL_FILE]);
        let is_symlink = dirent.is_symbolic_link();
        let is_directory = dirent.is_directory();
        let base = ScannedSkill { name: dirent.name, dir, skill_file, is_symlink, ..Default::default() };
        if is_symlink {
            let error = match follow(&base.dir).await {
                Ok(Some(target)) if target.is_directory() => None,
                Ok(Some(_)) => continue,
                Ok(None) => Some(broken_symlink(&base.dir).await),
                Err(error) => Some(error),
            };
            if error.is_some() {
                skills.push(ScannedSkill { error, ..base });
                continue;
            }
        } else if !is_directory {
            continue;
        }
        let error = match follow(&base.skill_file).await {
            Ok(Some(skill_stat)) if skill_stat.is_file() => None,
            Ok(Some(_)) => Some(format!("{} is not a file", base.skill_file)),
            Ok(None) => continue,
            Err(error) => Some(error),
        };
        if error.is_some() {
            skills.push(ScannedSkill { error, ..base });
            continue;
        }
        let ReadDocument { frontmatter, description, error } = read_document(&base.skill_file).await;
        skills.push(ScannedSkill { frontmatter, description, error, ..base });
    }
    Ok(skills)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScanCommandsOptions {
    pub nested: bool,
}

fn visit_commands<'a>(
    dir: &'a str,
    prefix: &'a str,
    depth: usize,
    options: ScanCommandsOptions,
    commands: &'a mut Vec<ScannedCommand>,
) -> LocalBoxFuture<'a, rt::Result<()>> {
    Box::pin(async move {
        for dirent in entries(dir).await? {
            if dirent.name.starts_with('.') {
                continue;
            }
            let path = path::join(&[dir, &dirent.name]);
            let is_symlink = dirent.is_symbolic_link();
            let followed = if is_symlink { follow(&path).await } else { Ok(None) };
            let target = followed.as_ref().ok().and_then(Option::as_ref);
            let is_dir = if is_symlink { target.is_some_and(Stats::is_directory) } else { dirent.is_directory() };
            let is_file = if is_symlink { target.is_some_and(Stats::is_file) } else { dirent.is_file() };
            if is_dir {
                if options.nested && depth == 0 {
                    let folder = format!("{}/", dirent.name);
                    if let Err(error) = visit_commands(&path, &folder, depth + 1, options, commands).await {
                        // `git/`, so that it never takes the place of a command `git`.
                        let error = Some(format!("{path}: {}", error.message()));
                        commands.push(ScannedCommand { name: folder, file: path, is_symlink, error, ..Default::default() });
                    }
                }
                continue;
            }
            let Some(stem) = dirent.name.strip_suffix(".md").filter(|stem| !stem.is_empty()) else { continue };
            let name = format!("{prefix}{stem}");
            if is_symlink && target.is_none() {
                let error = match followed {
                    Err(error) => error,
                    Ok(_) => broken_symlink(&path).await,
                };
                commands.push(ScannedCommand { name, file: path, is_symlink, error: Some(error), ..Default::default() });
                continue;
            }
            if !is_file {
                continue;
            }
            let ReadDocument { frontmatter, description, error } = read_document(&path).await;
            commands.push(ScannedCommand { name, file: path, frontmatter, description, is_symlink, error });
        }
        Ok(())
    })
}

/// The commands under `root`: every visible `*.md` file (symlinks followed), and with `nested` every `*.md` one folder level down, named
/// `folder/file`. An unparseable frontmatter is an `error` on its entry, a folder that cannot be listed an entry `folder/` with an `error`.
/// A missing root answers an empty list.
pub async fn scan_commands(root: &str, options: ScanCommandsOptions) -> rt::Result<Vec<ScannedCommand>> {
    let mut commands = Vec::new();
    visit_commands(root, "", 0, options, &mut commands).await?;
    Ok(commands)
}

fn visit_skill_files<'a>(dir: &'a str, prefix: &'a str, files: &'a mut Vec<String>) -> LocalBoxFuture<'a, rt::Result<()>> {
    Box::pin(async move {
        for dirent in entries(dir).await? {
            if files.len() >= SKILL_FILES_MAX {
                return Ok(());
            }
            let rel = format!("{prefix}{}", dirent.name);
            if dirent.is_directory() {
                if !SKILL_FILES_SKIP_DIRS.contains(&dirent.name.as_str()) {
                    visit_skill_files(&path::join(&[dir, &dirent.name]), &format!("{rel}/"), files).await?;
                }
            } else if rel != SKILL_FILE {
                files.push(rel);
            }
        }
        Ok(())
    })
}

/// The skill's files other than its top-level `SKILL.md`, as `/`-separated paths relative to `dir`, sorted. Symlinks inside are listed, never
/// followed; `node_modules` and `.git` are skipped; at most `SKILL_FILES_MAX`.
pub async fn read_skill_files(dir: &str) -> rt::Result<Vec<String>> {
    let mut files = Vec::new();
    visit_skill_files(dir, "", &mut files).await?;
    rt::sort::sort(&mut files);
    Ok(files)
}

/// What [`write_skill`] and [`write_command`] write: TS passes a `MarkdownDocumentDraft`, whose frontmatter there may also hold what a YAML
/// parse gave (a date). Converts from the wire draft.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct MarkdownItemDraft {
    pub name: String,
    pub frontmatter: Frontmatter,
    pub body: String,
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

/// The frontmatter to write for `path`: the draft's, merged into the file's own unless told not to.
async fn frontmatter_for(path: &str, draft: &MarkdownItemDraft, merge_existing: bool, yaml: FrontmatterYamlOptions) -> rt::Result<Frontmatter> {
    let fresh = merge_frontmatter(&Frontmatter::new(), &draft.frontmatter);
    if !merge_existing {
        return Ok(fresh);
    }
    let Some(text) = read_text_if_exists(path).await? else { return Ok(fresh) };
    let existing = parse_markdown_document(&text, yaml).map_err(|error| profile_errors::unreadable(path, error.message()))?.frontmatter;
    Ok(merge_frontmatter(&existing, &draft.frontmatter))
}

/// Serializes and checks that the text reads back: frontmatter is validated before anything is written.
fn render(frontmatter: &Frontmatter, body: &str, yaml: FrontmatterYamlOptions) -> rt::Result<String> {
    let text = serialize_markdown_document(frontmatter, body, yaml)?;
    parse_markdown_document(&text, yaml)
        .map_err(|error| profile_errors::invalid_item(format!("The frontmatter cannot be written: {}", error.message())))?;
    Ok(text)
}

fn verified_options(options: &MarkdownWriteOptions) -> VerifiedWriteOptions {
    let yaml = FrontmatterYamlOptions { yaml: options.yaml };
    ProfileWriteOptions::new(options.backups.clone(), options.agent.clone()).verified(move |text| parse_markdown_document(text, yaml).map(drop))
}

/// Writes `<root>/<draft.name>/SKILL.md` (creating the directory). The name must be a valid skill name; the frontmatter's `name` is always set
/// to it (every agent requires the two to match) and comes first in a new file. Other files of the skill are left alone. Fails with
/// `CONFIG_UNREADABLE` when merging into a `SKILL.md` that does not parse.
pub async fn write_skill(root: &str, draft: impl Into<MarkdownItemDraft>, options: &MarkdownWriteOptions) -> rt::Result<ProfileWriteResult> {
    let draft = draft.into();
    assert_skill_name(&draft.name)?;
    assert_safe_segment(&draft.name)?;
    let path = path::join(&[root, &draft.name, SKILL_FILE]);
    let yaml = FrontmatterYamlOptions { yaml: options.yaml };
    let mut frontmatter = frontmatter_for(&path, &draft, options.merge_existing.unwrap_or(true), yaml).await?;
    let name = yaml_js::Value::from(&draft.name);
    if frontmatter.contains_key("name") {
        frontmatter.insert("name".to_owned(), name);
    } else {
        frontmatter.shift_insert(0, "name".to_owned(), name);
    }
    write_profile_file_verified(&path, render(&frontmatter, &draft.body, yaml)?, &verified_options(options)).await
}

/// Writes `<root>/<draft.name>.md`; `git/pr` lands in `<root>/git/pr.md`. The name must be a valid command name. Fails with
/// `CONFIG_UNREADABLE` when merging into a file that does not parse.
pub async fn write_command(root: &str, draft: impl Into<MarkdownItemDraft>, options: &MarkdownWriteOptions) -> rt::Result<ProfileWriteResult> {
    let draft = draft.into();
    assert_command_name(&draft.name)?;
    let segments: Vec<&str> = draft.name.split('/').collect();
    for segment in &segments {
        assert_safe_segment(segment)?;
    }
    let path = format!("{}.md", path::join(&[&[root], segments.as_slice()].concat()));
    let yaml = FrontmatterYamlOptions { yaml: options.yaml };
    let frontmatter = frontmatter_for(&path, &draft, options.merge_existing.unwrap_or(true), yaml).await?;
    write_profile_file_verified(&path, render(&frontmatter, &draft.body, yaml)?, &verified_options(options)).await
}

#[cfg(test)]
#[path = "markdown_items_test.rs"]
mod markdown_items_test;
