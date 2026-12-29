//! Port of packages/config/src/fs.ts: the filesystem helpers (`@orquester/config/fs`; not in the barrel).
use rt::fs::{lstat, readdir, readlink, realpath};
use rt::{ErrorClass, path, str16};
use std::borrow::Cow;

/// Thrown when a path escapes its sandbox root.
#[derive(Clone, Debug, PartialEq)]
pub struct FsSandboxError {
    pub message: String,
}
impl FsSandboxError {
    /// `new FsSandboxError(message)`.
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for FsSandboxError {
    /// The class sets no `name`: it is `Error`'s.
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn class_name(&self) -> Cow<'static, str> {
        "FsSandboxError".into()
    }
}

/// The most dangling symlinks followed in one path: Linux gives up (ELOOP) at the same count.
const MAX_DANGLING_LINKS: usize = 40;

/// Resolve `target` to a realpath and confirm it is inside `root` (also a realpath). Rejects `..` traversal and symlink escapes.
/// For a target that does not exist yet the deepest existing ancestor is realpath'd, then the remaining segments are appended; a
/// dangling symlink on the way stands for the path it names, which a write would create. A `FsSandboxError` when outside the root.
pub async fn assert_inside_fs_root(root: &str, target: &str) -> rt::Result<String> {
    let real_root = match realpath(root).await {
        Ok(real) => real,
        Err(_) => path::resolve(&[root]),
    };
    let mut ancestor = path::resolve(&[target]);
    let mut tail = String::new();
    let mut links = 0;
    loop {
        if let Ok(real) = realpath(&ancestor).await {
            ancestor = real;
            break;
        }
        let parent = path::dirname(&ancestor);
        if let Ok(link) = readlink(&ancestor).await {
            links += 1;
            if links > MAX_DANGLING_LINKS {
                return Err(FsSandboxError::new(format!("Too many symbolic links: {target}")).into());
            }
            ancestor = path::resolve(&[&realpath(&parent).await.unwrap_or(parent), &link]);
            continue;
        }
        if parent == ancestor {
            break;
        }
        tail = path::join(&[&path::basename(&ancestor), &tail]);
        ancestor = parent;
    }
    let final_path = path::join(&[&ancestor, &tail]);
    let rel = path::relative(&real_root, &final_path);
    if rel == ".." || rel.starts_with("../") || path::is_absolute(&rel) {
        return Err(FsSandboxError::new(format!("Path is outside the sandbox: {target}")).into());
    }
    Ok(final_path)
}

/// Whether renaming `source` to `target` (same directory) would land on another entry. On a case-insensitive filesystem `target` can be
/// `source` itself under another spelling, which is free; another hard link of the same file is not: rename(2) does nothing for two links of
/// one file. Names that differ beyond spelling are two links, and so is a spelling the directory lists as its own entry. Fails when `source`
/// is missing.
pub async fn rename_target_taken(source: &str, target: &str) -> rt::Result<bool> {
    let from = lstat(source).await?;
    let Ok(existing) = lstat(target).await else { return Ok(false) };
    if existing.dev != from.dev || existing.ino != from.ino {
        return Ok(true);
    }
    if fold_name(source) != fold_name(target) {
        return Ok(true);
    }
    Ok(readdir(&path::dirname(target)).await?.contains(&path::basename(target)))
}

/// A path's entry name with the differences removed that a case-insensitive filesystem ignores: case and Unicode composition.
fn fold_name(path: &str) -> String {
    str16::nfc(&path::basename(path).to_lowercase().to_uppercase())
}

#[cfg(test)]
#[path = "fs_test.rs"]
mod fs_test;
