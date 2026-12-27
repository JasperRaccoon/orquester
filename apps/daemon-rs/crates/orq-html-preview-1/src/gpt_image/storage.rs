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
use super::errors::{GptImageError, GptImageErrorCode};
use orq_api_5::api_pkg::{GPT_IMAGE_DEFAULT_PROJECT_FOLDER, GptImageSaveTo};
use rt::fs::{self, MkdirOptions};
use rt::path::{extname, is_absolute, join, relative, resolve};
use rt::stream::Bytes;
use rt::{Error, Result, re, str16};

#[cfg(test)]
#[path = "storage_test.rs"]
mod storage_test;

/// In UTF-16 units, as every length here.
const SLUG_MAX_CHARS: usize = 40;
const SAVE_AS_MAX_LENGTH: usize = 1024;
/// `-v2` … `-v999`: past that the folder is not a place to keep adding to.
const MAX_VERSIONS: i64 = 999;

/// An ASCII slug of the prompt, at most ~40 characters, cut at a word boundary; `image` when nothing is left.
pub fn prompt_slug(prompt: &str) -> String {
    let text = re!(r"[\u0300-\u036f]", "g").replace(&str16::nfkd(prompt), "").to_lowercase();
    let text = re!(r"[^a-z0-9]+", "g").replace(&text, " ");
    let mut slug = String::new();
    for word in text.split(' ').filter(|word| !word.is_empty()) {
        let next = if slug.is_empty() { word.to_owned() } else { format!("{slug}-{word}") };
        if next.len() > SLUG_MAX_CHARS {
            if slug.is_empty() {
                slug = word[..SLUG_MAX_CHARS].to_owned();
            }
            break;
        }
        slug = next;
    }
    if slug.is_empty() { "image".to_owned() } else { slug }
}

/// `dir` is `parent` or inside it (both already resolved).
fn within(dir: &str, parent: &str) -> bool {
    let rel = relative(parent, dir);
    rel.is_empty() || (!rel.starts_with("..") && !is_absolute(&rel))
}

fn not_allowed(what: impl std::fmt::Display) -> Error {
    GptImageError::new(GptImageErrorCode::InvalidArgument, format!("save_as: {what}")).into()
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
    let folder_setting = match input.setting {
        GptImageSaveTo::Project { folder } => Some(folder),
        GptImageSaveTo::Chat => None,
    };
    if input.save_as.is_none() && folder_setting.is_none() {
        return Ok(PlannedSave::Chat { reason: None });
    }
    let chat = |reason: &str| Ok(PlannedSave::Chat { reason: Some(reason.to_owned()) });
    if input.project_path.is_empty() {
        return chat("This chat has no project, so the image is kept with the chat only.");
    }
    if input.in_box {
        return chat("This chat runs in a box, so the image is kept with the chat only; it is not written into the box's project.");
    }
    let project = |target: String| Ok(PlannedSave::Project { project_path: input.project_path.to_owned(), target });
    let Some(save_as) = input.save_as else {
        let folder = folder_setting.map(String::as_str).filter(|folder| !folder.is_empty()).unwrap_or(GPT_IMAGE_DEFAULT_PROJECT_FOLDER);
        return project(format!("{}/", folder.trim_end_matches('/')));
    };
    let raw = str16::trim(save_as);
    if raw.is_empty() || str16::len(raw) > SAVE_AS_MAX_LENGTH || re!(r"[\u0000-\u001f\u007f]").test(raw) {
        return Err(not_allowed("give a project-relative path, e.g. assets/logo.png or assets/."));
    }
    let folder = raw.ends_with('/');
    let root = resolve(&[input.project_path]);
    let rel = relative(&root, &resolve(&[&root, raw]));
    if rel.starts_with("..") || is_absolute(&rel) {
        return Err(not_allowed("path is not allowed: it must be inside this chat's project."));
    }
    if rel.is_empty() {
        if !folder {
            return Err(not_allowed("give a file name or a folder ending in /."));
        }
        return project("./".to_owned());
    }
    project(if folder { format!("{rel}/") } else { rel })
}

/// The real folder `rel_dir` names inside the project, created as needed. Each existing step must resolve inside the project's real path; a missing one is
/// created inside the checked parent.
async fn contained_folder(real_project: &str, rel_dir: &str) -> Result<String> {
    let mut current = real_project.to_owned();
    for segment in rel_dir.split('/').filter(|part| !matches!(*part, "" | ".")) {
        let next = join(&[&current, segment]);
        let missing = match fs::lstat(&next).await {
            Ok(_) => false,
            Err(error) if error.code() == Some("ENOENT") => true,
            Err(error) => return Err(error),
        };
        if missing
            && let Err(error) = fs::mkdir(&next, MkdirOptions::new()).await
            && error.code() != Some("EEXIST")
        {
            return Err(error);
        }
        let real = fs::realpath(&next).await?;
        if !within(&real, real_project) {
            return Err(not_allowed("path is not allowed: it leads outside this chat's project."));
        }
        if !fs::lstat(&real).await?.is_directory() {
            return Err(not_allowed(format!("{segment} is a file, not a folder.")));
        }
        current = real;
    }
    Ok(current)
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
    let real_root = fs::realpath(&input.fs_root).await?;
    let real_project = fs::realpath(&input.project_path).await?;
    if !within(&real_project, &real_root) {
        return Err(not_allowed("path is not allowed: this chat's project is outside the workspaces folder."));
    }
    let (rel_dir, name) = input.target.rsplit_once('/').unwrap_or(("", &input.target));
    let folder_target = input.target.ends_with('/');
    let mut base = if folder_target { prompt_slug(&input.prompt) } else { name.to_owned() };
    // The bytes decide the extension: `icon.jpg` for a PNG becomes `icon.png`.
    let given = extname(&base);
    if !given.is_empty() {
        base.truncate(base.len() - given.len());
        if base.is_empty() {
            base = prompt_slug(&input.prompt);
        }
    }
    let ext = &input.ext;
    let dir = contained_folder(&real_project, rel_dir).await?;
    for version in 1..=MAX_VERSIONS {
        let name = if version == 1 { format!("{base}{ext}") } else { format!("{base}-v{version}{ext}") };
        let file = join(&[&dir, &name]);
        let handle = match fs::open_with_mode(&file, "wx", 0o644).await {
            Ok(handle) => handle,
            Err(error) if error.code() == Some("EEXIST") => continue,
            Err(error) => return Err(error),
        };
        if let Err(error) = handle.write_file(&input.bytes).await {
            _ = handle.close().await;
            _ = fs::unlink(&file).await;
            return Err(error);
        }
        handle.close().await?;
        let relative_path = [rel_dir, &name].into_iter().filter(|part| !matches!(*part, "" | ".")).collect::<Vec<_>>().join("/");
        return Ok(SavedIntoProject { path: join(&[&input.project_path, &relative_path]), relative_path });
    }
    Err(not_allowed(format!("every name from {base}{ext} to {base}-v{MAX_VERSIONS}{ext} is taken; pass another save_as.")))
}
