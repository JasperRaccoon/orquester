//! Port of apps/daemon/src/mcp/fs-tools.ts
use orq_boxes_1::boxes::contracts::BoxRegistry;
pub use orq_contracts_1::mcp::daemon_api_contract::{ListFilesEntry, ListFilesEntryKind, ListFilesResult, ReadFileWindowOptions, ReadFileWindowResult};
use orq_mcp_1::mcp::errors::ToolError;
use rt::{ErrorClass, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::rc::Rc;

pub const MAX_FS_ENTRIES: usize = 500;
pub const DEFAULT_READ_BYTES: i64 = 64 * 1024;
pub const MAX_READ_BYTES: i64 = 256 * 1024;

/// [`FsTools::read_file_window`] on a directory: `read_file` lists it instead ([`FsTools::list_files`]).
///
/// TS's class extends `ToolError`; a downcast sees only this type, so a reader that asks `is::<ToolError>()` asks for this one too,
/// or uses [`FsDirectoryError::tool_error`]. `err.code()` and `err.message()` are the `ToolError`'s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FsDirectoryError;

impl FsDirectoryError {
    /// The `ToolError` it is.
    pub fn tool_error(&self) -> ToolError {
        ToolError::new("INVALID_ARGUMENT", "Path is a directory.")
    }
}

impl ErrorClass for FsDirectoryError {
    fn name(&self) -> Cow<'static, str> {
        "FsDirectoryError".into()
    }
    fn message(&self) -> String {
        self.tool_error().message
    }
    fn code(&self) -> Option<String> {
        Some(self.tool_error().code)
    }
    fn props(&self) -> Map<String, Value> {
        self.tool_error().props()
    }
}

/// [`FsTools::new`]'s options.
#[derive(Clone, Default)]
pub struct FsToolsOptions {
    pub fs_root: String,
    /// Where box projects are, asked at every read (absent: every path is a host path).
    pub boxes: Option<Rc<dyn Fn() -> Option<Rc<dyn BoxRegistry>>>>,
}

/// The two sandboxed file reads behind `DaemonApi`'s `list_directory` and `read_file_range`. A relative path is taken from `fs_root`.
#[derive(Clone)]
pub struct FsTools {
    opts: FsToolsOptions,
}

impl FsTools {
    pub fn new(opts: FsToolsOptions) -> Self {
        Self { opts }
    }

    /// A directory's first [`MAX_FS_ENTRIES`] entries, sorted by name; only files have a size.
    pub async fn list_files(&self, path: &str) -> Result<ListFilesResult> {
        todo!()
    }

    /// A text file's window, ending on a character boundary; a binary file is refused, a directory is a [`FsDirectoryError`].
    pub async fn read_file_window(&self, path: &str, opts: ReadFileWindowOptions) -> Result<ReadFileWindowResult> {
        todo!()
    }
}
