//! Port of apps/daemon/src/boxes/hub/builds.ts
//!
//! `orq-agent` builds served by `box_routes::agent_binary` and pushed by the version handshake. Builds come from `apps/box-agent/dist`
//! (`pnpm --filter @orquester/box-agent build`), else from `box_agent_builds_dir(appdir)`; when neither has a manifest the hub can
//! build into the appdir itself (needs Go). Every served file is checked against its manifest sha256 first.
use super::hub::BoxHubLogger;
use async_trait::async_trait;
use indexmap::IndexMap;
use rt::{Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `apps/box-agent/`, from the source tree the daemon runs in.
pub fn box_agent_source_dir() -> String {
    todo!()
}

/// One platform's build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxAgentBuild {
    pub platform: String,
    pub version: String,
    pub path: String,
    pub sha256: String,
    pub size: i64,
}

/// Where the hub gets `orq-agent` from.
#[async_trait(?Send)]
pub trait BoxAgentBuilds {
    /// The version boxes should run (TS `{ version }`); `None` when no build is available.
    async fn current(&self) -> Result<Option<String>>;
    /// One platform's verified build; `None` when there is none.
    async fn resolve(&self, platform: &str) -> Result<Option<BoxAgentBuild>>;
}

/// Options of [`create_box_agent_builds`].
#[derive(Clone, Default)]
pub struct BoxAgentBuildsOptions {
    pub appdir: String,
    /// Directories searched for `manifest.json`, in order (default: box-agent dist, then the appdir cache).
    pub dirs: Option<Vec<String>>,
    /// Build into the appdir cache when no manifest exists (default true).
    pub auto_build: Option<bool>,
    pub logger: Option<Rc<dyn BoxHubLogger>>,
}

/// The size and mtime a file had when its hash matched its manifest; re-hashed when it changes.
#[derive(Clone, Copy, PartialEq)]
struct Verified {
    mtime_ms: f64,
    size: i64,
}

struct ManifestBuilds {
    cache_dir: String,
    dirs: Vec<String>,
    auto_build: bool,
    logger: Option<Rc<dyn BoxHubLogger>>,
    verified: RefCell<IndexMap<String, Verified>>,
    building: RefCell<Option<Promise<Result<()>>>>,
    build_failed: Cell<bool>,
}

/// The builds of a manifest directory.
pub fn create_box_agent_builds(options: BoxAgentBuildsOptions) -> Rc<dyn BoxAgentBuilds> {
    todo!()
}
