//! Port of apps/daemon/src/boxes/remote/fs/search.ts
//!
//! Quick-open listing and content search for a box project (`/api/fs/files`, `/api/fs/search`), run IN the box: the same
//! `rg --files` / `git ls-files` listers and the same ripgrep argument building and `--json` parsing as the host (`search.rs`),
//! spawned through the box link. Cancellation kills the box process (the request's signal, composed with the 10 s backstop).
//!
//! What differs from the host is only how the daemon learns about files it did not get from rg: sizes and the "no symlinked parent"
//! check come from one `fs.readdir` per directory (a box answers a directory's entries with their kinds and sizes in one round
//! trip), never one `lstat` per file.
//!
//! Without rg in the box: listing falls back to `git ls-files`, then a breadth-first walk over `fs.readdir`. Literal search falls
//! back to the node engine over box reads, its files pre-filtered by `git grep -l` where git can answer (so only files that contain
//! the text are read over the link), else a walk. Regex search needs rg, as on the host. `git grep -i` folds ASCII case only, so a
//! case-insensitive query with non-ASCII letters skips the pre-filter.
use super::project_fs::BoxProjectFs;
use orq_api_5::api_pkg::{FsFilesResponse, FsSearchResponse};
use orq_root_2::search::{ListProjectFilesOptions, SearchProjectFilesOptions};
use rt::Result;

/// `list_project_files` for a box project; `root` is the contained host path of the listed directory.
pub async fn list_box_project_files(fs: &BoxProjectFs, root: &str, options: ListProjectFilesOptions) -> Result<FsFilesResponse> {
    todo!()
}

/// The options of [`search_box_project_files`]: the host engine's.
pub type BoxSearchOptions = SearchProjectFilesOptions;

/// `search_project_files` for a box project; `root` is the contained host path of the searched directory.
pub async fn search_box_project_files(fs: &BoxProjectFs, root: &str, options: BoxSearchOptions) -> Result<FsSearchResponse> {
    todo!()
}
