//! Port of apps/daemon/src/agent-profile/import/scan.ts
//!
//! Agent profile imports: finding the skills and commands in a cloned or extracted tree (spec §6). The walk never follows a symlink
//! (`lstat` and `Dirent` types only):
//!
//! - every directory up to [`SCAN_MAX_DEPTH`] levels below the root (skipping `.git`, `node_modules`, `__MACOSX`) that holds a
//!   `SKILL.md` is a skill; the walk does not descend into it. Its name is the frontmatter `name` when that is a valid skill name, else
//!   the directory's name made into one (the root's own name is `root_name`);
//! - every `.md` file directly in a directory named `commands`, or one folder below it (`commands/git/pr.md` → `git/pr`), is a command;
//! - a candidate holding a symlink anywhere (its `SKILL.md`, a file or a folder inside the skill, a command file) is skipped with a
//!   note, as is one whose frontmatter does not parse or whose name cannot be made valid.
use orq_agent_profile_infra_2::agent_profile::infra::{
    Frontmatter, FrontmatterYamlOptions, SKILL_FILE, is_valid_command_name, is_valid_skill_name, parse_markdown_document,
};
use orq_api_5::api_pkg::ProfileDocumentKind;
use rt::fs::{Dirent, lstat, read_file_to_string, readdir_types};
use rt::path::{basename, join};
use rt::{LocalBoxFuture, str16};

/// Directory levels below the scan root a skill or `commands` folder may sit at.
const SCAN_MAX_DEPTH: usize = 6;
/// Largest `SKILL.md` or command file read.
const SCAN_MAX_FILE_BYTES: i64 = 1024 * 1024;
/// Most candidates one scan offers.
const SCAN_MAX_CANDIDATES: usize = 500;
/// Most "skipped symlink" notes listed one by one.
const MAX_SYMLINK_NOTES: usize = 10;

const SKIP_DIRS: &[&str] = &[".git", "node_modules", "__MACOSX"];

/// One skill or command a scan found.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ScannedImportCandidate {
    /// The path relative to the scan root (`.` for the root itself).
    pub r#ref: String,
    pub kind: ProfileDocumentKind,
    /// A valid skill name / command path (`git/pr`).
    pub name: String,
    pub description: Option<String>,
    /// Absolute: the skill's directory or the command's file.
    pub path: String,
}

/// What [`scan_import_tree`] returns.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ImportScan {
    pub candidates: Vec<ScannedImportCandidate>,
    pub notes: Vec<String>,
}

/// `raw` as a skill name: lowercase, every run of other characters one `-`, trimmed to 64; `None` when nothing is left.
pub fn to_skill_name(raw: &str) -> Option<String> {
    let name = rt::re!(r"[\u0300-\u036f]", "g").replace(&str16::nfkd(raw), "").to_lowercase();
    let name = rt::re!(r"[^a-z0-9]+", "g").replace(&name, "-");
    let name = rt::re!(r"^-+|-+$", "g").replace(&name, "");
    let name = str16::slice(&name, 0, 64).trim_end_matches('-').to_owned();
    is_valid_skill_name(&name).then_some(name)
}

async fn sorted_entries(dir: &str) -> rt::Result<Vec<Dirent>> {
    let mut entries = readdir_types(dir).await?;
    entries.sort_by(|a, b| str16::compare(&a.name, &b.name));
    Ok(entries)
}

fn child_rel(rel: &str, name: &str) -> String {
    if rel.is_empty() { name.to_owned() } else { format!("{rel}/{name}") }
}

fn description(frontmatter: &Frontmatter) -> Option<String> {
    let value = str16::trim(frontmatter.get("description")?.as_str()?);
    (!value.is_empty()).then(|| value.to_owned())
}

/// The first symlink under `dir` (relative), or `None`; never follows one. A loop, not the recursion of TS: a poll of nested futures
/// takes stack for every level, and a hostile tree is thousands deep.
async fn first_symlink(dir: &str) -> rt::Result<Option<String>> {
    let mut levels = vec![(dir.to_owned(), String::new(), sorted_entries(dir).await?.into_iter())];
    while let Some((dir, rel, entries)) = levels.last_mut() {
        let Some(entry) = entries.next() else {
            levels.pop();
            continue;
        };
        let child_rel = child_rel(rel, &entry.name);
        if entry.is_symbolic_link() {
            return Ok(Some(child_rel));
        }
        if entry.is_directory() {
            let child = join(&[dir, &entry.name]);
            let entries = sorted_entries(&child).await?.into_iter();
            levels.push((child, child_rel, entries));
        }
    }
    Ok(None)
}

/// The markdown file's frontmatter, or the reason it cannot be imported (the inner `Err`).
async fn read_document(path: &str) -> rt::Result<Result<Frontmatter, String>> {
    let st = lstat(path).await?;
    if st.size > SCAN_MAX_FILE_BYTES {
        return Ok(Err(format!("it is larger than {SCAN_MAX_FILE_BYTES} bytes")));
    }
    let text = read_file_to_string(path).await;
    let document = text.and_then(|text| parse_markdown_document(&text, FrontmatterYamlOptions::default()));
    Ok(document.map(|document| document.frontmatter).map_err(|error| error.message().to_owned()))
}

struct Scanner<'a> {
    root_name: &'a str,
    candidates: Vec<ScannedImportCandidate>,
    notes: Vec<String>,
    symlinks: Vec<String>,
    truncated: bool,
}

impl Scanner<'_> {
    fn add(&mut self, candidate: ScannedImportCandidate) {
        if self.candidates.len() >= SCAN_MAX_CANDIDATES {
            self.truncated = true;
            return;
        }
        self.candidates.push(candidate);
    }

    fn walk<'s>(&'s mut self, dir: &'s str, rel: &'s str, depth: usize) -> LocalBoxFuture<'s, rt::Result<()>> {
        Box::pin(async move {
            let entries = sorted_entries(dir).await?;
            if let Some(skill_file) = entries.iter().find(|entry| entry.name == SKILL_FILE) {
                return self.skill(dir, rel, skill_file).await;
            }
            if basename(dir) == "commands" {
                return self.commands(dir, rel, &entries).await;
            }
            for entry in &entries {
                let child_rel = child_rel(rel, &entry.name);
                if entry.is_symbolic_link() {
                    self.symlinks.push(child_rel);
                } else if entry.is_directory() && !SKIP_DIRS.contains(&entry.name.as_str()) && depth < SCAN_MAX_DEPTH {
                    self.walk(&join(&[dir, &entry.name]), &child_rel, depth + 1).await?;
                }
            }
            Ok(())
        })
    }

    async fn skill(&mut self, dir: &str, rel: &str, skill_file: &Dirent) -> rt::Result<()> {
        let r#ref = if rel.is_empty() { "." } else { rel };
        if !skill_file.is_file() {
            let what = if skill_file.is_symbolic_link() { "a symlink" } else { "not a file" };
            self.notes.push(format!("Skipped {ref}: its {SKILL_FILE} is {what}."));
            return Ok(());
        }
        if let Some(link) = first_symlink(dir).await? {
            self.notes.push(format!("Skipped {ref}: it contains a symlink ({link})."));
            return Ok(());
        }
        let frontmatter = match read_document(&join(&[dir, SKILL_FILE])).await? {
            Ok(frontmatter) => frontmatter,
            Err(problem) => {
                self.notes.push(format!("Skipped {ref}: {SKILL_FILE} could not be read ({problem})."));
                return Ok(());
            }
        };
        let declared = frontmatter.get("name").and_then(|name| name.as_str()).filter(|name| is_valid_skill_name(name));
        let name = match declared {
            Some(declared) => Some(declared.to_owned()),
            None if rel.is_empty() => to_skill_name(self.root_name),
            None => to_skill_name(&basename(dir)),
        };
        let Some(name) = name else {
            self.notes.push(format!("Skipped {ref}: no valid skill name could be made from it."));
            return Ok(());
        };
        self.add(ScannedImportCandidate {
            r#ref: r#ref.to_owned(),
            kind: ProfileDocumentKind::Skill,
            name,
            description: description(&frontmatter),
            path: dir.to_owned(),
        });
        Ok(())
    }

    async fn commands(&mut self, dir: &str, rel: &str, entries: &[Dirent]) -> rt::Result<()> {
        for entry in entries {
            let child_rel = child_rel(rel, &entry.name);
            let path = join(&[dir, &entry.name]);
            if entry.is_symbolic_link() && !entry.name.to_lowercase().ends_with(".md") {
                self.symlinks.push(child_rel);
            } else if entry.is_directory() && !SKIP_DIRS.contains(&entry.name.as_str()) {
                for nested in sorted_entries(&path).await? {
                    let nested_path = join(&[dir, &entry.name, &nested.name]);
                    self.command(&nested_path, &format!("{child_rel}/{}", nested.name), &nested, Some(&entry.name)).await?;
                }
            } else {
                self.command(&path, &child_rel, entry, None).await?;
            }
        }
        Ok(())
    }

    async fn command(&mut self, path: &str, r#ref: &str, entry: &Dirent, folder: Option<&str>) -> rt::Result<()> {
        if !entry.name.to_lowercase().ends_with(".md") {
            return Ok(());
        }
        if entry.is_symbolic_link() {
            self.notes.push(format!("Skipped {ref}: it is a symlink."));
            return Ok(());
        }
        if !entry.is_file() {
            return Ok(());
        }
        let leaf = to_skill_name(&str16::slice(&entry.name, 0, -3));
        let name = match folder {
            None => leaf,
            Some(folder) => leaf.zip(to_skill_name(folder)).map(|(leaf, prefix)| format!("{prefix}/{leaf}")),
        };
        let Some(name) = name.filter(|name| is_valid_command_name(name)) else {
            self.notes.push(format!("Skipped {ref}: no valid command name could be made from it."));
            return Ok(());
        };
        let frontmatter = match read_document(path).await? {
            Ok(frontmatter) => frontmatter,
            Err(problem) => {
                self.notes.push(format!("Skipped {ref}: it could not be read ({problem})."));
                return Ok(());
            }
        };
        self.add(ScannedImportCandidate {
            r#ref: r#ref.to_owned(),
            kind: ProfileDocumentKind::Command,
            name,
            description: description(&frontmatter),
            path: path.to_owned(),
        });
        Ok(())
    }

    fn finish(self) -> ImportScan {
        let mut notes = self.notes;
        notes.extend(self.symlinks.iter().take(MAX_SYMLINK_NOTES).map(|rel| format!("Skipped symlink {rel}.")));
        if self.symlinks.len() > MAX_SYMLINK_NOTES {
            notes.push(format!("Skipped {} more symlinks.", self.symlinks.len() - MAX_SYMLINK_NOTES));
        }
        if self.truncated {
            notes.push(format!("Only the first {SCAN_MAX_CANDIDATES} items are offered."));
        }
        ImportScan { candidates: self.candidates, notes }
    }
}

/// The candidates under `root` (a directory the caller owns and has checked holds no link above it). `root_name` names a skill found at
/// the root itself.
pub async fn scan_import_tree(root: &str, root_name: &str) -> rt::Result<ImportScan> {
    let mut scanner = Scanner { root_name, candidates: Vec::new(), notes: Vec::new(), symlinks: Vec::new(), truncated: false };
    scanner.walk(root, "", 0).await?;
    Ok(scanner.finish())
}

#[cfg(test)]
#[path = "scan_test.rs"]
mod scan_test;
