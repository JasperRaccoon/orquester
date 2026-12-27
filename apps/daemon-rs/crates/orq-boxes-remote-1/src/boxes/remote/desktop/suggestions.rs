//! Port of apps/daemon/src/boxes/remote/desktop/suggestions.ts
//!
//! What the desktop routes ask of a box project that is not about one desktop: whether its VM can run desktops at all, and the
//! launch dialog's reads (the VM's installed `.desktop` apps, the project's executables) through the box.
use crate::boxes::remote::fs::project_fs::{BoxProjectFs, ProjectFs, ProjectFsBoundedReadOptions, ProjectFsEntryKind, ProjectFsStatOptions};
use async_trait::async_trait;
use orq_api_5::api_pkg::BoxOs;
use orq_desktops_x11_1::desktops::suggestions::{SuggestionsDirEntry, SuggestionsFs, SuggestionsStat};
use rt::{Error, Result};
use std::rc::Rc;

/// A `.desktop` file larger than this is no app entry.
const MAX_DESKTOP_ENTRY_BYTES: i64 = 256 * 1024;

/// `build/` dirs visited for executables in a VM: each is a round trip.
pub const BOX_DESKTOP_MAX_BUILD_DIRS: usize = 200;

/// Why a box with that OS (`connection.sys().os`) cannot run desktops (they need Linux), or `None` when it can.
pub fn box_desktop_refusal(os: BoxOs) -> Option<String> {
    let name = match os {
        BoxOs::Linux => return None,
        BoxOs::Darwin => "macOS",
        _ => "Windows",
    };
    Some(format!("Desktops run only in Linux VMs; this project's VM runs {name}."))
}

struct BoxSuggestionsFs(BoxProjectFs);

#[async_trait(?Send)]
impl SuggestionsFs for BoxSuggestionsFs {
    async fn list(&self, path: &str) -> Result<Vec<SuggestionsDirEntry>> {
        let entries = self.0.readdir(path).await?;
        Ok(entries.into_iter().map(|entry| SuggestionsDirEntry { name: entry.name, is_directory: entry.kind == ProjectFsEntryKind::Dir }).collect())
    }
    async fn read_text(&self, path: &str) -> Result<String> {
        let bytes = self.0.read(path, ProjectFsBoundedReadOptions::new(MAX_DESKTOP_ENTRY_BYTES)).await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
    async fn stat(&self, path: &str) -> Result<SuggestionsStat> {
        match self.0.stat(path, ProjectFsStatOptions::default()).await? {
            Some(info) => Ok(SuggestionsStat { is_file: info.kind == ProjectFsEntryKind::File, mode: info.mode }),
            None => Err(Error::new(format!("ENOENT: {path}")).with_code("ENOENT")),
        }
    }
}

/// The suggestions' reads over a box link (host paths, mapped by [`BoxProjectFs`]).
pub fn box_suggestions_fs(fs: BoxProjectFs) -> Rc<dyn SuggestionsFs> {
    Rc::new(BoxSuggestionsFs(fs))
}
