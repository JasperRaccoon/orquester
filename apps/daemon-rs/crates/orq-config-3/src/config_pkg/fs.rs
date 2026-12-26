//! Port of packages/config/src/fs.ts: the filesystem-sandbox helpers (`@orquester/config/fs`; not in the barrel).
use rt::ErrorClass;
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
}

/// Resolve `target` to a realpath and confirm it is inside `root` (also a realpath). Rejects `..` traversal and symlink escapes.
/// For a target that does not exist yet the deepest existing ancestor is realpath'd, then the remaining segments are appended.
/// A `FsSandboxError` when outside the root.
pub async fn assert_inside_fs_root(root: &str, target: &str) -> rt::Result<String> {
    todo!()
}
