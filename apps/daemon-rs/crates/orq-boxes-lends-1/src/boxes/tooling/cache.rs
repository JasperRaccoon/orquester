//! Port of apps/daemon/src/boxes/tooling/cache.ts
//!
//! The host cache of verified tooling archives for boxes (spec §10): `box_tooling_archive_path(appdir, { tool, version, os, arch, libc })`. Only the
//! daemon downloads; a box receives bytes the daemon checked against the release's sha512 integrity. A cached file is hashed again before every use, so
//! a truncated or altered file is downloaded afresh rather than sent.
use indexmap::IndexSet;
use orq_boxes_1::boxes::contracts::ToolTarget;
use orq_boxes_sync_1::boxes::tooling::types::ToolArtifact;
use rt::Result;
use rt::abort::AbortSignal;
use std::rc::{Rc, Weak};

/// The platform tarballs are ~15–50 MB; a stalled download must not hold a provision forever.
const TOOLING_DOWNLOAD_TIMEOUT_MS: i64 = 10 * 60_000;

/// The constructor argument of [`ToolingArchiveCache`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolingArchiveCacheOptions {
    /// The appdir base; the cache dir comes from the `config_pkg` helper.
    pub base_dir: String,
}

/// The archives already downloaded.
pub struct ToolingArchiveCache {
    this: Weak<Self>,
    options: ToolingArchiveCacheOptions,
}
impl ToolingArchiveCache {
    /// Touches nothing.
    pub fn new(options: ToolingArchiveCacheOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self { this: this.clone(), options })
    }
    /// The host path of `artifact` for `target`, verified; downloaded first when no verified copy is cached. Concurrent calls for one archive share one
    /// download, which carries on for the others when `signal` aborts. Fails with a `ToolingStepError`.
    pub async fn ensure(&self, artifact: &ToolArtifact, target: &ToolTarget, signal: &AbortSignal) -> Result<String> {
        todo!()
    }
    /// Delete every cached version of `tool` not in `keep` (all platforms).
    pub async fn prune(&self, tool: &str, keep: &IndexSet<String>) -> Result<()> {
        todo!()
    }
}
