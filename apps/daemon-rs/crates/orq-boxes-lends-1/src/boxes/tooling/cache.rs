//! Port of apps/daemon/src/boxes/tooling/cache.ts
//!
//! The host cache of verified tooling archives for boxes: `box_tooling_archive_path(appdir, { tool, version, os, arch, libc })`. Only the
//! daemon downloads; a box receives bytes the daemon checked against the release's sha512 integrity. A cached file is hashed again before every use, so
//! a truncated or altered file is downloaded afresh rather than sent.
use indexmap::IndexMap;
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::{sha512_base64, sha512_digests};
use orq_boxes_1::boxes::contracts::ToolTarget;
use orq_boxes_sync_1::boxes::tooling::types::{ToolArtifact, ToolingStep, ToolingStepError};
use orq_config_3::config_pkg::{BoxToolingArchiveKey, box_tooling_archive_path, box_tooling_cache_dir};
use rt::abort::AbortSignal;
use rt::crypto::random_uuid;
use rt::fetch::{RequestInit, fetch};
use rt::fs::{self, MkdirOptions, RmOptions, WriteStreamOptions, create_write_stream};
use rt::stream::{PipelineOptions, pipeline_with};
use rt::{Deferred, Error, Promise, Result, path, re};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// The platform tarballs are ~15–50 MB; a stalled download must not hold a provision forever.
const TOOLING_DOWNLOAD_TIMEOUT_MS: i64 = 10 * 60_000;

/// A tool id or version becomes a directory name: no separators, no "..".
fn is_safe_tooling_segment(value: &str) -> bool {
    re!(r"^[0-9A-Za-z][0-9A-Za-z.+_-]*$").test(value) && !value.contains("..")
}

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
    /// Downloads in flight by cache path: concurrent provisions of one archive share one.
    inflight: RefCell<IndexMap<String, Promise<Result<String>>>>,
}
impl ToolingArchiveCache {
    /// Touches nothing.
    pub fn new(options: ToolingArchiveCacheOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self { this: this.clone(), options, inflight: RefCell::default() })
    }
    /// The host path of `artifact` for `target`, verified; downloaded first when no verified copy is cached. Concurrent calls for one archive share one
    /// download, which carries on for the others when `signal` aborts. Fails with a `ToolingStepError`.
    pub async fn ensure(&self, artifact: &ToolArtifact, target: &ToolTarget, signal: &AbortSignal) -> Result<String> {
        let ToolArtifact { tool, version, .. } = artifact;
        let unresolved = |message: String| Err(ToolingStepError::new(ToolingStep::Resolve, message).into());
        if !is_safe_tooling_segment(tool) || !is_safe_tooling_segment(version) {
            return unresolved(format!("invalid tool \"{tool}\" or version \"{version}\""));
        }
        if !artifact.url.starts_with("https://") {
            return unresolved(format!("{tool}@{version} has no https archive"));
        }
        let digests = sha512_digests(&artifact.integrity);
        if digests.is_empty() {
            return unresolved(format!("{tool}@{version} has no sha512 integrity"));
        }
        let key = BoxToolingArchiveKey {
            tool: tool.clone(),
            version: version.clone(),
            os: target.os.to_string(),
            arch: target.arch.to_string(),
            libc: target.libc.map(|libc| libc.to_string()),
        };
        let file = box_tooling_archive_path(&self.options.base_dir, &key);
        let running = self.inflight.borrow().get(&file).cloned();
        let pending = running.unwrap_or_else(|| {
            let (this, url, target) = (self.this.clone(), artifact.url.clone(), file.clone());
            let pending = rt::spawn(async move {
                let filled = fill(&target, &url, &digests).await;
                if let Some(this) = this.upgrade() {
                    this.inflight.borrow_mut().shift_remove(&target);
                }
                filled
            });
            self.inflight.borrow_mut().insert(file, pending.clone());
            pending
        });
        abortable(pending, signal).await
    }
    /// Delete every cached version of `tool` (all platforms) that `in_use` denies when its turn comes.
    pub async fn prune(&self, tool: &str, in_use: impl Fn(&str) -> bool) -> Result<()> {
        if !is_safe_tooling_segment(tool) {
            return Ok(());
        }
        let dir = path::join(&[&box_tooling_cache_dir(&self.options.base_dir), tool]);
        let versions = match fs::readdir(&dir).await {
            Err(error) if error.code() == Some("ENOENT") => Vec::new(),
            versions => versions?,
        };
        for version in versions {
            // A download in flight for that version is kept too: a provision is about to use it.
            let version_dir = path::resolve(&[&dir, &version]);
            let downloading = self.inflight.borrow().keys().any(|file| path::resolve(&[&path::dirname(file)]) == version_dir);
            if !in_use(&version) && !downloading {
                fs::rm(&path::join(&[&dir, &version]), RmOptions::new().recursive(true).force(true)).await?;
            }
        }
        Ok(())
    }
}

async fn fill(file: &str, url: &str, digests: &[String]) -> Result<String> {
    if fs::stat(file).await.is_ok_and(|info| info.is_file()) {
        if digests.contains(&sha512_base64(file).await?) {
            return Ok(file.to_owned());
        }
        fs::rm(file, RmOptions::new().force(true)).await?;
    }
    fs::mkdir(&path::dirname(file), MkdirOptions::new().recursive(true).mode(0o700)).await?;
    let partial = format!("{file}.tmp-{}", random_uuid());
    let filled = download(file, &partial, url, digests).await;
    _ = fs::rm(&partial, RmOptions::new().force(true)).await;
    filled.map(|()| file.to_owned())
}

async fn download(file: &str, partial: &str, url: &str, digests: &[String]) -> Result<()> {
    let timeout = AbortSignal::timeout(TOOLING_DOWNLOAD_TIMEOUT_MS);
    if let Err(error) = fetch_to(partial, url, &timeout).await {
        let message = match timeout.aborted() {
            true => format!("timed out after {}s", TOOLING_DOWNLOAD_TIMEOUT_MS / 1000),
            false => error.message().to_owned(),
        };
        return Err(ToolingStepError::new(ToolingStep::Download, message).into());
    }
    if !digests.contains(&sha512_base64(partial).await?) {
        return Err(ToolingStepError::new(ToolingStep::Integrity, "the download does not match the registry's sha512 integrity").into());
    }
    fs::rename(partial, file).await
}

async fn fetch_to(partial: &str, url: &str, timeout: &AbortSignal) -> Result<()> {
    let response = fetch(url, RequestInit { signal: Some(timeout.clone()), ..Default::default() }).await?;
    let Some(body) = response.body().filter(|_| response.ok()) else {
        return Err(Error::new(format!("HTTP {} from {url}", response.status())));
    };
    let sink = create_write_stream(partial, WriteStreamOptions { mode: Some(0o600), ..Default::default() });
    pipeline_with(&[&body.to_readable(), &sink], PipelineOptions { signal: Some(timeout.clone()), ..Default::default() }).await
}

/// `pending`, or a failure as soon as `signal` aborts (the shared download carries on for others).
async fn abortable(pending: Promise<Result<String>>, signal: &AbortSignal) -> Result<String> {
    if signal.aborted() {
        return Err(ToolingStepError::new(ToolingStep::Download, "cancelled").into());
    }
    let outcome = Deferred::new();
    let (cancelled, done) = (outcome.clone(), outcome.clone());
    let listener = signal.on_abort(move |_| {
        cancelled.reject(ToolingStepError::new(ToolingStep::Download, "cancelled").into());
    });
    rt::spawn(async move {
        done.resolve(pending.await);
    })
    .detach();
    let result = outcome.promise().await;
    signal.off(listener);
    result
}
