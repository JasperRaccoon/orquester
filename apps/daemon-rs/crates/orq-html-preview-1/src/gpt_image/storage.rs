//! Port of apps/daemon/src/gpt-image/storage.ts
//!
//! Writing a generated image into the caller's project (design `docs/superpowers/specs/2026-11-10-gpt-image-plugin-design.md` §7.2–7.4).
//!
//! - **Where:** `save_as` (a project-relative file, or a folder ending in `/`) wins over the plugin's `saveTo`; a folder gets a prompt slug name
//!   (`dog-in-snow.png`).
//! - **Never overwrite:** a taken name becomes `name-v2.png`, `name-v3.png`, … Each file is created with `O_CREAT|O_EXCL`, so two concurrent calls never
//!   claim one name and an existing symlink is never followed.
//! - **Containment:** every folder on the way is checked after realpath to stay inside the project's real path, itself inside the workspaces root; a
//!   folder is created only after its parent passed.
//! - A chat with no project, or in a box, gets no project file: [`planned_save`] says why.
use orq_api_5::api_pkg::GptImageSaveTo;
use rt::Result;
use rt::stream::Bytes;

/// In UTF-16 units, as every length here.
const SLUG_MAX_CHARS: usize = 40;
const SAVE_AS_MAX_LENGTH: usize = 1024;
/// `-v2` … `-v999`: past that the folder is not a place to keep adding to.
const MAX_VERSIONS: i64 = 999;

/// An ASCII slug of the prompt, at most ~40 characters, cut at a word boundary; `image` when nothing is left.
pub fn prompt_slug(prompt: &str) -> String {
    todo!()
}

/// Where a call's image goes besides the chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlannedSave {
    /// Nowhere; `reason` when a project file was wanted.
    Chat { reason: Option<String> },
    /// `target` is project-relative: a file, or a folder ending in `/`.
    Project { project_path: String, target: String },
}

/// [`planned_save`]'s input.
#[derive(Clone, Debug)]
pub struct PlannedSaveInput<'a> {
    pub save_as: Option<&'a str>,
    pub setting: &'a GptImageSaveTo,
    /// "" with none.
    pub project_path: &'a str,
    pub in_box: bool,
}

/// Where this call's image goes besides the chat. An explicit `save_as` that leaves the project is refused here (a `GptImageError`), before anything is
/// generated.
pub fn planned_save(input: PlannedSaveInput<'_>) -> Result<PlannedSave> {
    todo!()
}

/// [`save_into_project`]'s input.
#[derive(Clone, Debug)]
pub struct SaveIntoProjectInput {
    pub fs_root: String,
    pub project_path: String,
    /// From [`planned_save`].
    pub target: String,
    pub prompt: String,
    pub bytes: Bytes,
    /// The image's own extension, with the dot (`.png`).
    pub ext: String,
}

/// [`save_into_project`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedIntoProject {
    /// As the project spells it.
    pub path: String,
    pub relative_path: String,
}

/// Write `bytes` at `target` without overwriting anything.
pub async fn save_into_project(input: SaveIntoProjectInput) -> Result<SavedIntoProject> {
    todo!()
}
