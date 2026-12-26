//! Port of apps/daemon/src/boxes/hub/builds.ts
//!
//! `orq-agent` builds served by `box_routes::agent_binary` and pushed by the version handshake. Builds come from `apps/box-agent/dist`
//! (`pnpm --filter @orquester/box-agent build`), else from `box_agent_builds_dir(appdir)`; when neither has a manifest the hub can
//! build into the appdir itself (needs Go). Every served file is checked against its manifest sha256 first.
use super::hub::BoxHubLogger;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::BOX_AGENT_PLATFORMS;
use orq_config_3::config_pkg::box_agent_builds_dir;
use rt::fs::{MkdirOptions, ReadStreamOptions, create_read_stream};
use rt::process::{SpawnOptions, Stdio, node_path, spawn};
use rt::{Deferred, Error, Promise, Result, crypto, json, str16};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// `apps/box-agent/`, from the source tree the daemon runs in.
pub fn box_agent_source_dir() -> String {
    format!("{}/", rt::path::join(&[&rt::assets::path(""), "../../box-agent"]))
}

struct ManifestEntry {
    sha256: String,
    size: f64,
}

struct Manifest {
    version: String,
    platforms: IndexMap<String, ManifestEntry>,
}

fn parse_manifest(value: &Value) -> Option<Manifest> {
    let version = value.get("version")?.as_str()?;
    let platforms = value.get("platforms").filter(|platforms| platforms.is_object() || platforms.is_array())?;
    let mut out = IndexMap::new();
    for (platform, entry) in platforms.as_object().into_iter().flatten() {
        let sha256 = json::get_str(entry, &["sha256"]).filter(|sha256| rt::re!(r"^[0-9a-f]{64}$").test(sha256));
        if let (Some(sha256), Some(size)) = (sha256, json::get_num(entry, &["size"])) {
            out.insert(platform.clone(), ManifestEntry { sha256: sha256.to_owned(), size });
        }
    }
    Some(Manifest { version: version.to_owned(), platforms: out })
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

async fn sha256_file(path: &str) -> Result<String> {
    let done = Deferred::new();
    let hash = Rc::new(RefCell::new(crypto::sha256()));
    let stream = create_read_stream(path, ReadStreamOptions::default());
    let updating = hash.clone();
    stream.on_data(move |chunk| updating.borrow_mut().push(chunk));
    let failed = done.clone();
    stream.on_error(move |error| _ = failed.reject(error.clone()));
    let ended = done.clone();
    stream.on_end(move || _ = ended.resolve(Ok(hash.borrow().clone().digest_hex())));
    done.promise().await
}

/// The size and mtime a file had when its hash matched its manifest; re-hashed when it changes.
#[derive(Clone, Copy, PartialEq)]
struct Verified {
    mtime_ms: f64,
    size: i64,
}

struct ManifestBuilds {
    this: Weak<ManifestBuilds>,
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
    let cache_dir = box_agent_builds_dir(&options.appdir);
    let dirs = options.dirs.unwrap_or_else(|| vec![rt::path::join(&[&box_agent_source_dir(), "dist"]), cache_dir.clone()]);
    Rc::new_cyclic(|this| ManifestBuilds {
        this: this.clone(),
        cache_dir,
        dirs,
        auto_build: options.auto_build.unwrap_or(true),
        logger: options.logger,
        verified: RefCell::default(),
        building: RefCell::default(),
        build_failed: Cell::new(false),
    })
}

/// Runs box-agent's own build script into `out_dir`.
async fn run_build(out_dir: String, logger: Option<Rc<dyn BoxHubLogger>>) -> Result<()> {
    rt::fs::mkdir(&out_dir, MkdirOptions::RECURSIVE.mode(0o700)).await?;
    if let Some(logger) = &logger {
        logger.info("building orq-agent", &[("outDir", out_dir.as_str().into())]);
    }
    let child = spawn(
        &node_path(),
        &["--import", "tsx", "scripts/build.ts", "--out", &out_dir],
        SpawnOptions { cwd: Some(box_agent_source_dir()), stdio: [Stdio::Ignore, Stdio::Ignore, Stdio::Pipe].into(), ..Default::default() },
    )?;
    let done: Deferred<Result<()>> = Deferred::new();
    let stderr: Rc<RefCell<String>> = Rc::default();
    let tail = stderr.clone();
    child.stderr().on_data(move |chunk| {
        let mut tail = tail.borrow_mut();
        tail.push_str(&String::from_utf8_lossy(chunk));
        *tail = str16::slice_from(&tail, -4000).into_owned();
    });
    let failed = done.clone();
    child.once_error(move |error| _ = failed.reject(error.clone()));
    let ended = done.clone();
    child.once_exit(move |code, _| {
        if code == Some(0) {
            ended.resolve(Ok(()));
        } else {
            let code = code.map_or_else(|| "null".to_owned(), |code| code.to_string());
            ended.reject(Error::new(format!("orq-agent build failed ({code}): {}", str16::trim(&stderr.borrow()))));
        }
    });
    done.promise().await
}

impl ManifestBuilds {
    async fn find_manifest(&self) -> Option<(String, Manifest)> {
        for dir in &self.dirs {
            // Missing or unreadable: try the next directory.
            let Ok(text) = rt::fs::read_file_to_string(&rt::path::join(&[dir, "manifest.json"])).await else { continue };
            if let Some(manifest) = json::parse(&text).ok().as_ref().and_then(parse_manifest) {
                return Some((dir.clone(), manifest));
            }
        }
        None
    }

    /// The build running now, or a new one.
    fn build(&self) -> Promise<Result<()>> {
        if let Some(building) = &*self.building.borrow() {
            return building.clone();
        }
        let (this, run) = (self.this.clone(), run_build(self.cache_dir.clone(), self.logger.clone()));
        let done = Deferred::new();
        let building = done.promise();
        self.building.replace(Some(building.clone()));
        rt::spawn(async move {
            let result = run.await;
            if let Some(this) = this.upgrade() {
                this.building.take();
            }
            done.resolve(result);
        })
        .detach();
        building
    }

    async fn manifest(&self) -> Option<(String, Manifest)> {
        let found = self.find_manifest().await;
        if found.is_some() || !self.auto_build || self.build_failed.get() {
            return found;
        }
        if let Err(error) = self.build().await {
            // Do not retry a failing build on every connect; a daemon restart retries.
            self.build_failed.set(true);
            if let Some(logger) = &self.logger {
                logger.warn("orq-agent build unavailable", &[("error", error.message().into())]);
            }
            return None;
        }
        self.find_manifest().await
    }
}

#[async_trait(?Send)]
impl BoxAgentBuilds for ManifestBuilds {
    async fn current(&self) -> Result<Option<String>> {
        Ok(self.manifest().await.map(|(_, manifest)| manifest.version))
    }
    async fn resolve(&self, platform: &str) -> Result<Option<BoxAgentBuild>> {
        if !BOX_AGENT_PLATFORMS.contains(&platform) {
            return Ok(None);
        }
        let Some((dir, manifest)) = self.manifest().await else { return Ok(None) };
        let Some(entry) = manifest.platforms.get(platform) else { return Ok(None) };
        let path = rt::path::join(&[&dir, platform, if platform.starts_with("win32-") { "orq-agent.exe" } else { "orq-agent" }]);
        let Ok(info) = rt::fs::stat(&path).await else { return Ok(None) };
        let now = Verified { mtime_ms: info.mtime_ms(), size: info.size };
        let cached = self.verified.borrow().get(&path).copied();
        if cached != Some(now) {
            if info.size as f64 != entry.size || sha256_file(&path).await? != entry.sha256 {
                if let Some(logger) = &self.logger {
                    logger.warn("orq-agent build does not match its manifest", &[("platform", platform.into())]);
                }
                return Ok(None);
            }
            self.verified.borrow_mut().insert(path.clone(), now);
        }
        Ok(Some(BoxAgentBuild { platform: platform.to_owned(), version: manifest.version, path, sha256: entry.sha256.clone(), size: entry.size as i64 }))
    }
}
