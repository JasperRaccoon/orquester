//! Port of apps/daemon/src/desktops/suggestions.ts
//!
//! Launch-dialog suggestions: installed `.desktop` apps and the project's own executables. Recent launches come from the
//! manager. For a VM desktop the same reads go to the VM ([`SuggestionsFs`]).

use async_trait::async_trait;
use orq_api_5::api_pkg::{DesktopEntrySource, DesktopEntrySuggestion};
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
        let _ = path;
        todo!()
    }
    async fn read_text(&self, path: &str) -> rt::Result<String> {
        rt::fs::read_file_to_string(path).await
    }
    async fn stat(&self, path: &str) -> rt::Result<SuggestionsStat> {
        let _ = path;
        todo!()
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
    let _ = home;
    todo!()
}

/// Drop the Exec field codes (`%f %F %u %U %d %D %n %N %i %c %k %v %m`) and turn `%%` into `%`; the rest of the line is kept as
/// the shell command.
pub fn strip_field_codes(exec: &str) -> String {
    let _ = exec;
    todo!()
}

/// One `.desktop` file → a suggestion, or `None` when it is not a launchable, visible, graphical Application (`NoDisplay`,
/// `Hidden` and `Terminal` apps are skipped). Only the `[Desktop Entry]` group and unlocalized keys are read.
pub fn parse_desktop_entry(text: &str, source: DesktopEntrySource) -> Option<DesktopEntrySuggestion> {
    let _ = (text, source);
    todo!()
}

/// Every visible app in `dirs` (TS default: `desktop_entry_dirs(None)`), a user file overriding the system file of the same
/// name, sorted by name.
pub async fn scan_desktop_entries(dirs: &[DesktopEntryDir], fs: &dyn SuggestionsFs) -> Vec<DesktopEntrySuggestion> {
    let _ = (dirs, fs);
    todo!()
}

/// Project-relative paths of the executables a desktop app is likely to be: regular files with an exec bit directly in the
/// project, in `bin/`, and in any `bin/` under `build/` up to 4 levels deep. Hidden entries and symlinked directories are not
/// followed; capped at 50. `max_build_dirs` (default 2000) bounds the directories visited: each read in a VM is a round trip.
pub async fn find_project_executables(project_path: &str, fs: &dyn SuggestionsFs, max_build_dirs: Option<usize>) -> Vec<String> {
    let _ = (project_path, fs, max_build_dirs);
    todo!()
}
