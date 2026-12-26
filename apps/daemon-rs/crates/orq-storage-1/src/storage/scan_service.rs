//! Port of apps/daemon/src/storage/scan-service.ts
use super::export_parser::ParsedScan;
use super::gdu::{GduProbe, GduProbeOptions, GduScanner};
use super::tree::{SavedScan, SubtreeQuery};
use super::types::{PathExists, StorageTreeMutations};
use super::volumes::{VolumeInfo, VolumeSpace};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{StorageScanFailure, StorageScanTrigger, StorageStatusResponse, StorageTreeResponse};
use orq_config_3::config_pkg::storage_scans_dir;
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::json::Value;
use rt::promise::Deferred;
use rt::time::Timer;
use rt::{LocalBoxFuture, Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// Hour (host-local) of the nightly scan of every volume.
const NIGHTLY_HOUR: i64 = 4;
/// The nightly run skips a volume scanned more recently than this.
const NIGHTLY_SKIP_MS: i64 = 20 * 60 * 60 * 1000;
/// Entries smaller than max(this, used / KEEP_DIVISOR) fold into their directory's `smaller`.
const MIN_KEEP_BYTES: i64 = 1024 * 1024;
const KEEP_DIVISOR: i64 = 500_000;
/// Export bytes per entry with `--output-attrs name,asize,dsize,ino`, generously rounded up.
const EXPORT_BYTES_PER_ENTRY: i64 = 96;
/// A scan never starts with less free space than this where the export is written.
const MIN_FREE_FOR_EXPORT: i64 = 256 * 1024 * 1024;

/// One volume's scan, as the scanner gets it.
#[derive(Clone, Debug)]
pub struct ScannerRun {
    pub scanner: GduScanner,
    pub volume: VolumeInfo,
    /// Absolute directories gdu must skip (other volumes below this one, the scans dir).
    pub ignore: Vec<String>,
    /// Where the export goes (the scans dir).
    pub work_dir: String,
    pub min_keep_bytes: i64,
    pub signal: AbortSignal,
}

/// [`StorageScanService::new`]'s options.
#[derive(Clone, Default)]
pub struct StorageScanServiceOptions {
    /// The appdir.
    pub base_dir: String,
    /// The daemon Broadcaster's `publish`: channel, event type, payload.
    pub publish: Option<Rc<dyn Fn(&str, &str, Value)>>,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
    /// Sessions' PATH for finding gdu (default: tmux's `session_path()`).
    pub path: Option<Rc<dyn Fn() -> String>>,
    // Seams for tests; the defaults are the real host.
    pub supported: Option<bool>,
    pub list_volumes: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Vec<VolumeInfo>>>>>,
    pub volume_space: Option<Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<VolumeSpace>>>>,
    pub locate_scanner: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Option<GduScanner>>>>>,
    pub run_scanner: Option<Rc<dyn Fn(ScannerRun) -> LocalBoxFuture<'static, Result<ParsedScan>>>>,
}

/// TS `Extract<StorageScanState, { state: "scanning" }>`.
struct ScanningState {
    volume: String,
    trigger: StorageScanTrigger,
    started_at: String,
    expected_duration_ms: Option<i64>,
    queued: Vec<String>,
}

/// An edit of a saved scan (a delete or a rename); true when the scan held it.
type ScanEdit = Rc<dyn Fn(&mut SavedScan) -> bool>;

struct RunningScan {
    state: RefCell<ScanningState>,
    controller: AbortController,
    /// Settled at the start, then the run's own promise. Never fails.
    done: RefCell<Promise<()>>,
    /// Deletes/renames applied while this scan ran, replayed onto its result.
    replay: RefCell<Vec<ScanEdit>>,
}

/// The real scanner: gdu exports to a temp file in the scans dir, which is parsed and always removed.
pub async fn run_gdu_scan(run: ScannerRun) -> Result<ParsedScan> {
    todo!()
}

/// Host storage scans: the volumes, one gdu scan at a time host-wide (manual or nightly), the latest pruned tree per volume (in memory and
/// on disk), the tree query, and keeping saved trees in step with storage deletes/renames. Every state change is published as
/// `storage.changed` with the full status.
pub struct StorageScanService {
    this: Weak<Self>,
    options: StorageScanServiceOptions,
    dir: String,
    supported: bool,
    probe: GduProbe,
    /// By volume id. The inner `Rc` is the scan object a write and the tree query share.
    scans: RefCell<IndexMap<String, Rc<RefCell<SavedScan>>>>,
    running: RefCell<Option<Rc<RunningScan>>>,
    last_error: RefCell<Option<StorageScanFailure>>,
    timer: RefCell<Option<Timer>>,
    next_at: Cell<Option<i64>>,
    disposed: Cell<bool>,
    /// Serializes saved-scan writes (scan results and mutations).
    writes: RefCell<Promise<()>>,
    /// Keeps published events in order.
    publishes: RefCell<Promise<()>>,
    /// Settles once [`StorageScanService::start`] has loaded the saved scans (or failed to). The transports serve before that, so every
    /// request waits on it: a scan started earlier would have its export removed as stale, and a status would say "never scanned".
    ready: Deferred<()>,
}
impl StorageScanService {
    /// Nothing runs before [`StorageScanService::start`]. `supported` is by default whether this is Linux.
    pub fn new(options: StorageScanServiceOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            dir: storage_scans_dir(&options.base_dir),
            supported: options.supported.unwrap_or(cfg!(target_os = "linux")),
            probe: GduProbe::new(GduProbeOptions { base_dir: options.base_dir.clone(), path: options.path.clone() }),
            options,
            scans: RefCell::default(),
            running: RefCell::default(),
            last_error: RefCell::default(),
            timer: RefCell::default(),
            next_at: Cell::default(),
            disposed: Cell::default(),
            writes: RefCell::new(Promise::resolved(())),
            publishes: RefCell::new(Promise::resolved(())),
            ready: Deferred::new(),
        })
    }

    /// Kill a gdu a previous daemon left running, load saved scans (dropping stale exports), schedule the nightly run and publish the
    /// loaded status.
    pub async fn start(&self) -> Result<()> {
        todo!()
    }

    /// Stop the schedule and any running scan (its gdu process group is killed). The timer and the scan stop at the first poll:
    /// `rt::spawn` it to go on meanwhile.
    pub async fn dispose(&self) {
        todo!()
    }

    /// Fails only when a volume or scanner lookup does.
    pub async fn status(&self) -> Result<StorageStatusResponse> {
        todo!()
    }

    /// Start a scan of `volume` (`trigger` is manual by default); resolves once it is running, with the status.
    pub async fn start_scan(&self, volume: &str, trigger: Option<StorageScanTrigger>) -> Result<StorageStatusResponse> {
        todo!()
    }

    /// Cancel the running scan (and the rest of a nightly run); resolves once it stopped.
    pub async fn cancel_scan(&self) -> Result<StorageStatusResponse> {
        todo!()
    }

    /// The part of `volume`'s saved scan to draw.
    pub async fn tree(&self, volume: &str, query: SubtreeQuery) -> Result<StorageTreeResponse> {
        todo!()
    }
}
#[async_trait(?Send)]
impl StorageTreeMutations for StorageScanService {
    fn size_of(&self, path: &str) -> i64 {
        todo!()
    }
    /// Never fails: the action already happened on disk, so a saved scan that cannot be rewritten (a full disk) is logged, and the
    /// in-memory tree, which every response is answered from, is still correct.
    async fn apply_delete(&self, path: &str) -> Result<()> {
        todo!()
    }
    async fn apply_partial_delete(&self, path: &str, exists: PathExists) -> Result<i64> {
        todo!()
    }
    async fn apply_rename(&self, from: &str, to: &str) -> Result<()> {
        todo!()
    }
}
