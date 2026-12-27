//! Port of apps/daemon/src/desktops/suggestions.ts
//!
//! Launch-dialog suggestions: installed `.desktop` apps and the project's own executables. Recent launches come from the
//! manager. For a VM desktop the same reads go to the VM ([`SuggestionsFs`]).

use async_trait::async_trait;
use orq_api_5::api_pkg::{DesktopEntrySource, DesktopEntrySuggestion};
use indexmap::IndexMap;
use rt::LocalBoxFuture;
use rt::intl::locale_compare;
use rt::path::join;
use rt::re;
use rt::sort::{sort, sort_by};
use rt::str16::trim;
use std::collections::HashMap;
use std::rc::Rc;

/// One entry of [`SuggestionsFs::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuggestionsDirEntry {
    pub name: String,
    pub is_directory: bool,
}

/// What [`SuggestionsFs::stat`] answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SuggestionsStat {
    pub is_file: bool,
    pub mode: i64,
}

/// The reads the suggestions make, on the machine the desktop runs on.
#[async_trait(?Send)]
pub trait SuggestionsFs {
    /// A directory's entries; a symlink is not a directory here. Fails when it cannot be read.
    async fn list(&self, path: &str) -> rt::Result<Vec<SuggestionsDirEntry>>;
    /// A file's text.
    async fn read_text(&self, path: &str) -> rt::Result<String>;
    /// Following symlinks; fails when there is nothing (or a dangling link).
    async fn stat(&self, path: &str) -> rt::Result<SuggestionsStat>;
}

/// This machine, as a unit type (`&HostSuggestionsFs` goes where a `&dyn SuggestionsFs` is asked for).
#[derive(Clone, Copy, Debug, Default)]
pub struct HostSuggestionsFs;

#[async_trait(?Send)]
impl SuggestionsFs for HostSuggestionsFs {
    async fn list(&self, path: &str) -> rt::Result<Vec<SuggestionsDirEntry>> {
        Ok(rt::fs::readdir_types(path).await?.into_iter().map(|entry| SuggestionsDirEntry { is_directory: entry.is_directory(), name: entry.name }).collect())
    }
    async fn read_text(&self, path: &str) -> rt::Result<String> {
        rt::fs::read_file_to_string(path).await
    }
    async fn stat(&self, path: &str) -> rt::Result<SuggestionsStat> {
        let info = rt::fs::stat(path).await?;
        Ok(SuggestionsStat { is_file: info.is_file(), mode: info.mode })
    }
}

/// This machine.
pub fn host_suggestions_fs() -> Rc<dyn SuggestionsFs> {
    Rc::new(HostSuggestionsFs)
}

/// One place `.desktop` entries are read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopEntryDir {
    pub path: String,
    pub source: DesktopEntrySource,
}

/// Where `.desktop` entries are read from, user entries overriding system ones by file name. `home` defaults to `os.homedir()`.
pub fn desktop_entry_dirs(home: Option<&str>) -> Vec<DesktopEntryDir> {
    let home = home.map_or_else(rt::os::homedir, str::to_owned);
    vec![
        DesktopEntryDir { path: "/usr/share/applications".into(), source: DesktopEntrySource::System },
        DesktopEntryDir { path: join(&[&home, ".local", "share", "applications"]), source: DesktopEntrySource::User },
    ]
}

/// Drop the Exec field codes (`%f %F %u %U %d %D %n %N %i %c %k %v %m`) and turn `%%` into `%`; the rest of the line is kept as
/// the shell command.
pub fn strip_field_codes(exec: &str) -> String {
    let line = re!(r"%(%|[a-zA-Z])", "g").replace_with(exec, |code| if code.str(1) == "%" { "\0" } else { "" });
    trim(&re!(r"\s+", "g").replace(&line, " ")).replace('\0', "%")
}

/// One `.desktop` file → a suggestion, or `None` when it is not a launchable, visible, graphical Application (`NoDisplay`,
/// `Hidden` and `Terminal` apps are skipped). Only the `[Desktop Entry]` group and unlocalized keys are read.
pub fn parse_desktop_entry(text: &str, source: DesktopEntrySource) -> Option<DesktopEntrySuggestion> {
    let mut fields: HashMap<&str, &str> = HashMap::new();
    let mut in_entry = false;
    for raw in re!(r"\r?\n").split(text) {
        let line = trim(raw);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|(key, _)| !key.is_empty()) else { continue };
        fields.entry(trim(key)).or_insert_with(|| trim(value));
    }
    if fields.get("Type").is_some_and(|r#type| *r#type != "Application") {
        return None;
    }
    for flag in ["NoDisplay", "Hidden", "Terminal"] {
        if fields.get(flag).is_some_and(|value| value.to_lowercase() == "true") {
            return None;
        }
    }
    let field = |key: &str| fields.get(key).copied().filter(|value| !value.is_empty());
    let (name, exec) = (field("Name")?, field("Exec")?);
    let command = strip_field_codes(exec);
    if command.is_empty() {
        return None;
    }
    Some(DesktopEntrySuggestion { name: name.into(), command, icon: field("Icon").map(str::to_owned), source })
}

/// Every visible app in `dirs` (TS default: `desktop_entry_dirs(None)`), a user file overriding the system file of the same
/// name, sorted by name.
pub async fn scan_desktop_entries(dirs: &[DesktopEntryDir], fs: &dyn SuggestionsFs) -> Vec<DesktopEntrySuggestion> {
    let mut by_file: IndexMap<String, Option<DesktopEntrySuggestion>> = IndexMap::new();
    for dir in dirs {
        let Ok(entries) = fs.list(&dir.path).await else { continue };
        for SuggestionsDirEntry { name, .. } in entries {
            if !name.ends_with(".desktop") {
                continue;
            }
            let Ok(text) = fs.read_text(&join(&[&dir.path, &name])).await else { continue };
            // A later dir (the user's) wins, including a user file that hides an app.
            by_file.insert(name, parse_desktop_entry(&text, dir.source));
        }
    }
    let mut entries: Vec<_> = by_file.into_values().flatten().collect();
    sort_by(&mut entries, |a, b| locale_compare(&a.name, &b.name));
    entries
}

const MAX_PROJECT_EXECUTABLES: usize = 50;
/// Deepest `bin/` dir searched under the project (`build/linux/editor-install/bin` is 4).
const MAX_EXECUTABLE_DEPTH: usize = 4;
/// Directories visited under `build/` at most, so a huge build tree stays cheap.
const MAX_BUILD_DIRS: usize = 2000;

struct ExecutableSearch<'a> {
    project_path: &'a str,
    fs: &'a dyn SuggestionsFs,
    max_build_dirs: usize,
    visited: usize,
    out: Vec<String>,
}
impl<'a> ExecutableSearch<'a> {
    async fn executables_in(&mut self, dir: &str, rel: &str) {
        let Ok(entries) = self.fs.list(dir).await else { return };
        let mut names: Vec<String> = entries.into_iter().map(|entry| entry.name).collect();
        sort(&mut names);
        for name in names {
            if self.out.len() >= MAX_PROJECT_EXECUTABLES {
                return;
            }
            if name.starts_with('.') {
                continue;
            }
            // An error is a dangling link, or a file gone meanwhile.
            if let Ok(info) = self.fs.stat(&join(&[dir, &name])).await
                && info.is_file
                && info.mode & 0o111 != 0
            {
                self.out.push(if rel.is_empty() { name } else { format!("{rel}/{name}") });
            }
        }
    }

    fn walk<'s>(&'s mut self, rel: String, depth: usize) -> LocalBoxFuture<'s, ()> {
        Box::pin(async move {
            if self.out.len() >= MAX_PROJECT_EXECUTABLES || depth >= MAX_EXECUTABLE_DEPTH || self.visited >= self.max_build_dirs {
                return;
            }
            let Ok(mut entries) = self.fs.list(&join(&[self.project_path, &rel])).await else { return };
            sort_by(&mut entries, |a, b| locale_compare(&a.name, &b.name));
            for entry in entries {
                // A symlink is not a directory here, so linked trees are not entered.
                if !entry.is_directory || entry.name.starts_with('.') || entry.name == "node_modules" {
                    continue;
                }
                self.visited += 1;
                let child = format!("{rel}/{}", entry.name);
                if entry.name == "bin" {
                    self.executables_in(&join(&[self.project_path, &child]), &child).await;
                } else {
                    self.walk(child, depth + 1).await;
                }
                if self.out.len() >= MAX_PROJECT_EXECUTABLES {
                    return;
                }
            }
        })
    }
}

/// Project-relative paths of the executables a desktop app is likely to be: regular files with an exec bit directly in the
/// project, in `bin/`, and in any `bin/` under `build/` up to 4 levels deep. Hidden entries and symlinked directories are not
/// followed; capped at 50. `max_build_dirs` (default 2000) bounds the directories visited: each read in a VM is a round trip.
pub async fn find_project_executables(project_path: &str, fs: &dyn SuggestionsFs, max_build_dirs: Option<usize>) -> Vec<String> {
    let mut search = ExecutableSearch { project_path, fs, max_build_dirs: max_build_dirs.unwrap_or(MAX_BUILD_DIRS), visited: 0, out: Vec::new() };
    search.executables_in(project_path, "").await;
    search.executables_in(&join(&[project_path, "bin"]), "bin").await;
    search.walk("build".into(), 1).await;
    search.out
}

#[cfg(test)]
#[path = "suggestions_test.rs"]
mod suggestions_test;
