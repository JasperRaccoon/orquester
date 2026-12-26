//! Port of apps/daemon/src/boxes/remote/fs/secret-files.ts
//!
//! The "Secret files" plugin for box projects (spec §8.7): a vault's files are the clone's runtime config, so for a clone that lives
//! in a box they are read, written and watched IN THE BOX (through [`BoxProjectFs`], git run in the box, and `fs.watch` events) with
//! the same safety rules as on the host (`files.rs`):
//!
//! - every parent below the clone root a real directory (no symlink, no nested repository), the file a regular file whose realpath
//!   stays in the clone;
//! - reads capped at SECRET_FILE_MAX_BYTES, retried when the file is swapped between the checks and the read (the identity is
//!   compared after the read);
//! - writes land in a temp file beside the target, whose realpath must be the path asked for (a parent swapped for a symlink is
//!   caught), then are renamed into place; `create_only` never replaces anything (a hard link `ln` in a POSIX box; elsewhere a last
//!   check right before the rename);
//! - a clone root whose realpath leaves the workspaces root is never written.
//!
//! [`box_aware_secret_file_io`] hands the service one set of file operations that picks the host helpers or these per clone path,
//! so the service itself is the same for both.
use super::project_fs::BoxProjectFs;
use orq_boxes_1::boxes::contracts::BoxRegistry;
use orq_secret_files_1::secret_files::files::{CloneFileRead, GitRunner, WriteCloneFileOptions};
use orq_secret_files_2::secret_files::service::{
    SecretFilesDirIdentityFn, SecretFilesFileOps, SecretFilesWatchChange, SecretFilesWatchFailure, SecretFilesWatchFn, SecretFilesWatchHandle,
};
use rt::Result;
use std::rc::Rc;

/// `read_clone_file` for a clone in a box.
pub async fn read_box_clone_file(fs: &BoxProjectFs, clone_root: &str, rel_path: &str) -> Result<CloneFileRead> {
    todo!()
}

/// `write_clone_file` for a clone in a box.
pub async fn write_box_clone_file(
    fs: &BoxProjectFs,
    clone_root: &str,
    rel_path: &str,
    content: &[u8],
    mode: Option<u32>,
    options: WriteCloneFileOptions,
) -> Result<()> {
    todo!()
}

/// `git` run in the box, with the host runner's environment and bounds. Fails on a non-zero exit or abort.
pub fn box_git_runner(fs: &BoxProjectFs) -> GitRunner {
    todo!()
}

/// Watch one directory of a box clone (non-recursive) through `fs.watch`. The box's watch dies with the link, so a link drop or
/// return reports a change (the service's check runs and re-arms) and then the watch as failed. Fails while the link is down.
pub fn watch_box_dir(
    fs: &BoxProjectFs,
    dir: &str,
    on_change: SecretFilesWatchChange,
    on_error: SecretFilesWatchFailure,
) -> Result<Rc<dyn SecretFilesWatchHandle>> {
    todo!()
}

/// The disk operations of `SecretFilesServiceOptions`.
#[derive(Clone)]
pub struct BoxAwareSecretFileIo {
    pub files: Rc<dyn SecretFilesFileOps>,
    pub watch: SecretFilesWatchFn,
    pub dir_identity: SecretFilesDirIdentityFn,
}

/// The secret-files service's disk operations, each routed by its clone (or directory) path: the host helpers for host projects, the
/// box versions above for box projects. A box that is not usable reads as `unreadable`, refuses writes, and has no watches (the
/// reconcile pass re-arms them once it is back). `boxes` is asked at each call (`None`: every project is the host's).
pub fn box_aware_secret_file_io(boxes: Rc<dyn Fn() -> Option<Rc<dyn BoxRegistry>>>) -> BoxAwareSecretFileIo {
    todo!()
}
