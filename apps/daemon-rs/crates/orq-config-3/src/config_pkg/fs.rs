//! Port of packages/config/src/fs.ts: the filesystem helpers (`@orquester/config/fs`; not in the barrel).
use rt::fs::{lstat, readdir, realpath};
use rt::{ErrorClass, path};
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

/// Resolve `target` to a realpath and confirm it is inside `root` (also a realpath). Rejects `..` traversal and symlink escapes.
/// For a target that does not exist yet the deepest existing ancestor is realpath'd, then the remaining segments are appended.
/// A `FsSandboxError` when outside the root.
pub async fn assert_inside_fs_root(root: &str, target: &str) -> rt::Result<String> {
    let real_root = match realpath(root).await {
        Ok(real) => real,
        Err(_) => path::resolve(&[root]),
    };
    let resolved = path::resolve(&[target]);
    let mut ancestor = resolved.clone();
    while realpath(&ancestor).await.is_err() {
        let parent = path::dirname(&ancestor);
        if parent == ancestor {
            break;
        }
        ancestor = parent;
    }
    let real_ancestor = realpath(&ancestor).await.unwrap_or_else(|_| ancestor.clone());
    let tail = path::relative(&ancestor, &resolved);
    let final_path = if tail.is_empty() { real_ancestor } else { path::join(&[&real_ancestor, &tail]) };
    let rel = path::relative(&real_root, &final_path);
    if rel == ".." || rel.starts_with("../") || path::is_absolute(&rel) {
        return Err(FsSandboxError::new(format!("Path is outside the sandbox: {target}")).into());
    }
    Ok(final_path)
}

/// Whether renaming `source` to `target` (same directory) would land on another entry. On a case-insensitive filesystem `target` can be
/// `source` itself under another spelling, which is free; another hard link of the same file is not. Only the directory's listing tells the
/// two apart, and rename(2) does nothing for two links of one file. Fails when `source` is missing.
pub async fn rename_target_taken(source: &str, target: &str) -> rt::Result<bool> {
    let from = lstat(source).await?;
    let Ok(existing) = lstat(target).await else { return Ok(false) };
    if existing.dev != from.dev || existing.ino != from.ino {
        return Ok(true);
    }
    Ok(readdir(&path::dirname(target)).await?.contains(&path::basename(target)))
}

#[cfg(test)]
#[path = "fs_test.rs"]
mod fs_test;
