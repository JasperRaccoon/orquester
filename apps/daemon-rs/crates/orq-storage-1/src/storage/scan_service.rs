//! Port of apps/daemon/src/storage/scan-service.ts
use super::errors::{format_bytes, storage_errors};
use super::export_parser::{ParsedScan, PruneOptions, parse_gdu_export};
use super::gdu::{GduExportRun, GduProbe, GduProbeOptions, GduScanner, ScanCancelledError, kill_leftover_scan, run_gdu_export};
use super::store::{EXPORT_SUFFIX, SCAN_PID_FILE, load_saved_scans, write_saved_scan};
use super::tree::{SavedScan, ScanNodeRef, SubtreeQuery, child_path, find_node, remove_from_scan, rename_in_scan, segments_below, subtree};
use super::types::{PathExists, StorageTreeMutations};
use super::volumes::{VolumeInfo, VolumeSpace, list_volumes, volume_space};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    STORAGE_CHANGED_EVENT, STORAGE_EVENTS_CHANNEL, StorageScanFailure, StorageScanState, StorageScanSummary, StorageScanTrigger, StorageScannerStatus,
    StorageStatusResponse, StorageTreeResponse, StorageVolume,
};
use orq_config_3::config_pkg::storage_scans_dir;
use rt::abort::{AbortController, AbortSignal};
use rt::console::Logger;
use rt::date::Date;
use rt::fs::{self, MkdirOptions, ReadStreamOptions, RmOptions, create_read_stream};
use rt::json::Value;
use rt::path::join;
use rt::promise::{Deferred, tick};
use rt::time::{Timer, now_ms};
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
const EXPORT_BYTES_PER_ENTRY: f64 = 96.0;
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

impl RunningScan {
    /// Aborts it; resolves once it stopped.
    async fn cancel(&self) {
        self.controller.abort();
        let done = self.done.borrow().clone();
        done.await;
    }
}

/// The real scanner: gdu exports to a temp file in the scans dir, which is parsed and always removed.
pub async fn run_gdu_scan(run: ScannerRun) -> Result<ParsedScan> {
    let out_file = join(&[&run.work_dir, &format!("{}{EXPORT_SUFFIX}", rt::crypto::random_uuid())]);
    let parsed: Result<ParsedScan> = async {
        run_gdu_export(GduExportRun {
            bin: run.scanner.path.clone(),
            root: run.volume.mount_point.clone(),
            ignore: run.ignore.clone(),
            out_file: out_file.clone(),
            cwd: run.work_dir.clone(),
            signal: Some(run.signal.clone()),
            cores: None,
            pid_file: Some(join(&[&run.work_dir, SCAN_PID_FILE])),
        })
        .await?;
        // Small chunks: parsing runs on the daemon's event loop, a few milliseconds per chunk.
        let export = create_read_stream(&out_file, ReadStreamOptions { high_water_mark: Some(256 * 1024), ..ReadStreamOptions::default() });
        let options = PruneOptions { min_keep_bytes: run.min_keep_bytes, max_unreadable_kept: None, signal: Some(run.signal.clone()) };
        parse_gdu_export((*export).clone(), options).await
    }
    .await;
    let parsed = parsed.map_err(|error| if run.signal.aborted() { ScanCancelledError.into() } else { error });
    let _ = fs::rm(&out_file, RmOptions::FORCE).await;
    parsed
}

/// Host storage scans: the volumes, one gdu scan at a time host-wide (manual or nightly), the latest pruned tree per volume (in memory and
/// on disk), the tree query, and keeping saved trees in step with storage deletes/renames. Every state change is published as
/// `storage.changed` with the full status.
pub struct StorageScanService {
    this: Weak<Self>,
    options: StorageScanServiceOptions,
    dir: String,
    supported: bool,
    probe: Rc<GduProbe>,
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
            probe: Rc::new(GduProbe::new(GduProbeOptions { base_dir: options.base_dir.clone(), path: options.path.clone() })),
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
        let loaded = self.load().await;
        self.ready.resolve(());
        if loaded? {
            self.publish();
        }
        Ok(())
    }

    /// Stop the schedule and any running scan (its gdu process group is killed). The timer and the scan stop at the first poll:
    /// `rt::spawn` it to go on meanwhile.
    pub async fn dispose(&self) {
        self.disposed.set(true);
        self.ready.resolve(());
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        self.next_at.set(None);
        let running = self.running.borrow().clone();
        if let Some(running) = running {
            running.cancel().await;
        }
    }

    /// Fails only when a volume or scanner lookup does.
    pub async fn status(&self) -> Result<StorageStatusResponse> {
        if !self.supported {
            return Ok(StorageStatusResponse {
                supported: false,
                scanner: StorageScannerStatus::default(),
                volumes: Vec::new(),
                scan: StorageScanState::Idle,
                last_error: None,
                next_scheduled_at: None,
            });
        }
        self.ready.promise().await;
        let (scanner, volumes) = (rt::spawn(self.locate()), rt::spawn(self.volumes()));
        let (scanner, volumes) = futures::try_join!(scanner, volumes)?;
        let scans = self.scans.borrow();
        let volumes = volumes.into_iter().map(|volume| StorageVolume {
            last_scan: scans.get(&volume.id).map(|scan| scan.borrow().summary.clone()),
            id: volume.id,
            mount_point: volume.mount_point,
            device: volume.device,
            fs_type: volume.fs_type,
            total_bytes: volume.total_bytes,
            used_bytes: volume.used_bytes,
            free_bytes: volume.free_bytes,
        });
        let (version, path) = scanner.map_or((None, None), |scanner| (scanner.version, Some(scanner.path)));
        Ok(StorageStatusResponse {
            supported: true,
            scanner: StorageScannerStatus { installed: version.is_some(), version, path },
            volumes: volumes.collect(),
            scan: self.running.borrow().as_ref().map_or(StorageScanState::Idle, |running| {
                let state = running.state.borrow();
                StorageScanState::Scanning {
                    volume: state.volume.clone(),
                    trigger: state.trigger,
                    started_at: state.started_at.clone(),
                    expected_duration_ms: state.expected_duration_ms,
                    queued: state.queued.clone(),
                }
            }),
            last_error: self.last_error.borrow().clone(),
            next_scheduled_at: self.next_at.get().map(rt::date::iso),
        })
    }

    /// Start a scan of `volume` (`trigger` is manual by default); resolves once it is running, with the status.
    pub async fn start_scan(&self, volume: &str, trigger: Option<StorageScanTrigger>) -> Result<StorageStatusResponse> {
        if !self.supported {
            return Err(storage_errors::unsupported().into());
        }
        self.ready.promise().await;
        self.refuse_second()?;
        let Some(scanner) = self.locate().await?.filter(|scanner| scanner.version.is_some()) else {
            return Err(storage_errors::scanner_missing().into());
        };
        let Some(target) = self.volumes().await?.into_iter().find(|candidate| candidate.id == volume) else {
            return Err(storage_errors::unknown_volume(volume).into());
        };
        self.check_free_space(&target).await?;
        self.refuse_second()?;
        if self.disposed.get() {
            return Err(storage_errors::os("The daemon is shutting down.").into());
        }
        self.begin(vec![target], trigger.unwrap_or(StorageScanTrigger::Manual), scanner);
        self.status().await
    }

    /// Cancel the running scan (and the rest of a nightly run); resolves once it stopped.
    pub async fn cancel_scan(&self) -> Result<StorageStatusResponse> {
        if !self.supported {
            return Err(storage_errors::unsupported().into());
        }
        self.ready.promise().await;
        let running = self.running.borrow().clone();
        if let Some(running) = running {
            running.state.borrow_mut().queued.clear();
            running.cancel().await;
        }
        self.status().await
    }

    /// The part of `volume`'s saved scan to draw.
    pub async fn tree(&self, volume: &str, query: SubtreeQuery) -> Result<StorageTreeResponse> {
        if !self.supported {
            return Err(storage_errors::unsupported().into());
        }
        self.ready.promise().await;
        if !self.volumes().await?.iter().any(|candidate| candidate.id == volume) {
            return Err(storage_errors::unknown_volume(volume).into());
        }
        let scan = self.scans.borrow().get(volume).cloned();
        let Some(scan) = scan else { return Err(storage_errors::no_scan(volume).into()) };
        let scan = scan.borrow();
        subtree(&scan, &query)
    }

    /// What [`Self::start`] does before requests are let in. False when there is nothing to do here.
    async fn load(&self) -> Result<bool> {
        if !self.supported || self.disposed.get() {
            return Ok(false);
        }
        fs::mkdir(&self.dir, MkdirOptions::RECURSIVE).await?;
        if kill_leftover_scan(&join(&[&self.dir, SCAN_PID_FILE])).await {
            self.warn("[storage] killed a gdu scan a previous daemon left running");
        }
        let scans = load_saved_scans(&self.dir).await;
        self.scans.replace(scans.into_iter().map(|(volume, scan)| (volume, Rc::new(RefCell::new(scan)))).collect());
        self.schedule();
        Ok(true)
    }

    fn warn(&self, line: &str) {
        if let Some(logger) = &self.options.logger {
            logger.warn(line);
        }
    }

    fn locate(&self) -> LocalBoxFuture<'static, Result<Option<GduScanner>>> {
        if let Some(locate) = &self.options.locate_scanner {
            return locate();
        }
        let probe = self.probe.clone();
        Box::pin(async move { Ok(probe.locate().await) })
    }

    fn volumes(&self) -> LocalBoxFuture<'static, Result<Vec<VolumeInfo>>> {
        match &self.options.list_volumes {
            Some(list) => list(),
            None => Box::pin(async { Ok(list_volumes(None).await) }),
        }
    }

    fn space(&self, path: &str) -> LocalBoxFuture<'static, Result<VolumeSpace>> {
        if let Some(space) = &self.options.volume_space {
            return space(path);
        }
        let path = path.to_owned();
        Box::pin(async move { Ok(volume_space(&path).await) })
    }

    fn publish(&self) {
        let (Some(publish), Some(this)) = (self.options.publish.clone(), self.this.upgrade()) else { return };
        let previous = self.publishes.borrow().clone();
        let published = rt::spawn(async move {
            previous.await;
            // Never before the caller goes on, as after a settled promise.
            tick().await;
            match this.status().await {
                Ok(status) => publish(STORAGE_EVENTS_CHANNEL, STORAGE_CHANGED_EVENT, rt::json::to_value(&status)),
                Err(error) => this.warn(&format!("[storage] status publish failed: {}", error.message())),
            }
        });
        self.publishes.replace(published);
    }

    // Running scans

    fn refuse_second(&self) -> Result<()> {
        match &*self.running.borrow() {
            Some(running) => Err(storage_errors::running(&running.state.borrow().volume).into()),
            None => Ok(()),
        }
    }

    /// The saved scan's summary of `volume`.
    fn last_scan<T>(&self, volume: &str, read: impl FnOnce(&StorageScanSummary) -> T) -> Option<T> {
        self.scans.borrow().get(volume).map(|scan| read(&scan.borrow().summary))
    }

    async fn check_free_space(&self, volume: &VolumeInfo) -> Result<()> {
        let (work_dir, target) = (rt::spawn(self.space(&self.dir)), rt::spawn(self.space(&volume.mount_point)));
        let (work_dir, target) = futures::try_join!(work_dir, target)?;
        let Some(free) = work_dir.free_bytes else { return Ok(()) };
        let entries = self.last_scan(&volume.id, |summary| summary.items).or(target.inodes_used).unwrap_or(0);
        let needed = MIN_FREE_FOR_EXPORT.max((entries as f64 * EXPORT_BYTES_PER_ENTRY * 1.25).ceil() as i64);
        if free < needed {
            return Err(storage_errors::os(&format!(
                "Not enough free disk space to scan {}: the scanner's export needs about {} in {}, and only {} is free.",
                volume.id,
                format_bytes(needed),
                self.dir,
                format_bytes(free)
            ))
            .into());
        }
        Ok(())
    }

    /// `queue` has at least one volume.
    fn begin(&self, queue: Vec<VolumeInfo>, trigger: StorageScanTrigger, scanner: GduScanner) {
        let (Some(this), Some(first)) = (self.this.upgrade(), queue.first()) else { return };
        let running = Rc::new(RunningScan {
            state: RefCell::new(ScanningState {
                volume: first.id.clone(),
                trigger,
                started_at: rt::date::now_iso(),
                expected_duration_ms: None,
                queued: queue[1..].iter().map(|volume| volume.id.clone()).collect(),
            }),
            controller: AbortController::new(),
            done: RefCell::new(Promise::resolved(())),
            replay: RefCell::default(),
        });
        self.running.replace(Some(running.clone()));
        let run = running.clone();
        let done = rt::spawn(async move {
            this.run_queue(&run, &queue, &scanner).await;
            tick().await;
            if this.running.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, &run)) {
                this.running.replace(None);
            }
            this.publish();
        });
        running.done.replace(done);
    }

    async fn run_queue(&self, running: &Rc<RunningScan>, queue: &[VolumeInfo], scanner: &GduScanner) {
        let signal = running.controller.signal();
        for (index, volume) in queue.iter().enumerate() {
            if signal.aborted() {
                return;
            }
            let expected_duration_ms = self.last_scan(&volume.id, |summary| summary.duration_ms);
            {
                let mut state = running.state.borrow_mut();
                state.volume = volume.id.clone();
                state.started_at = rt::date::now_iso();
                state.expected_duration_ms = expected_duration_ms;
                state.queued = queue[index + 1..].iter().map(|next| next.id.clone()).collect();
            }
            running.replay.take();
            self.publish();
            match self.scan_one(running, volume, scanner).await {
                Ok(()) => {
                    let mut last_error = self.last_error.borrow_mut();
                    if last_error.as_ref().is_some_and(|error| error.volume == volume.id) {
                        *last_error = None;
                    }
                }
                Err(error) => {
                    if error.is::<ScanCancelledError>() || signal.aborted() {
                        return;
                    }
                    let message = error.message().to_owned();
                    let line = format!("[storage] scan of {} failed: {message}", volume.id);
                    self.last_error.replace(Some(StorageScanFailure { volume: volume.id.clone(), message, at: rt::date::now_iso() }));
                    self.warn(&line);
                }
            }
        }
    }

    async fn scan_one(&self, running: &Rc<RunningScan>, volume: &VolumeInfo, scanner: &GduScanner) -> Result<()> {
        let trigger = running.state.borrow().trigger;
        if trigger == StorageScanTrigger::Schedule {
            self.check_free_space(volume).await?;
        }
        let started_at = now_ms();
        let mut ignore: Vec<String> = self
            .volumes()
            .await?
            .into_iter()
            .map(|other| other.mount_point)
            .filter(|mount| *mount != volume.mount_point && segments_below(&volume.mount_point, mount).is_some())
            .collect();
        ignore.push(self.dir.clone());
        let run = ScannerRun {
            scanner: scanner.clone(),
            volume: volume.clone(),
            ignore,
            work_dir: self.dir.clone(),
            min_keep_bytes: MIN_KEEP_BYTES.max(volume.used_bytes.unwrap_or(0) / KEEP_DIVISOR),
            signal: running.controller.signal(),
        };
        let parsed = match &self.options.run_scanner {
            Some(scan) => scan(run),
            None => Box::pin(run_gdu_scan(run)),
        }
        .await?;
        running.controller.signal().throw_if_aborted()?;
        let finished_at = now_ms();
        // Deletes/renames applied by now are already reflected in the used space read next.
        let reflected = running.replay.borrow().len();
        let used_bytes_at_scan = self.space(&volume.mount_point).await?.used_bytes;
        let root = parsed.root;
        let summary = {
            let root = root.borrow();
            StorageScanSummary {
                started_at: rt::date::iso(started_at),
                finished_at: rt::date::iso(finished_at),
                duration_ms: finished_at - started_at,
                trigger,
                scanner_version: parsed.scanner_version.or_else(|| scanner.version.clone()).unwrap_or_else(|| "unknown".to_owned()),
                scanned_bytes: root.size,
                apparent_bytes: root.apparent,
                items: root.items,
                unreadable_dirs: parsed.unreadable_dirs,
                // None through the first replay below (a replayed delete would lower it), then set.
                used_bytes_at_scan: None,
                unaccounted_bytes: 0,
            }
        };
        let mut scan = SavedScan { volume: volume.id.clone(), summary, root };
        let Some(this) = self.this.upgrade() else { return Ok(()) };
        let running = running.clone();
        self.write(async move {
            // gdu may have walked a path deleted or renamed while it ran: correct the tree. The used space read above already left out
            // what was deleted before it, so only later ones lower it.
            let replay = running.replay.borrow().clone();
            let (before, after) = replay.split_at(reflected);
            for apply in before {
                apply(&mut scan);
            }
            scan.summary.used_bytes_at_scan = used_bytes_at_scan;
            for apply in after {
                apply(&mut scan);
            }
            let scanned = scan.root.borrow().size;
            scan.summary.unaccounted_bytes = scan.summary.used_bytes_at_scan.map_or(0, |used| (used - scanned).max(0));
            write_saved_scan(&this.dir, &scan).await?;
            this.scans.borrow_mut().insert(scan.volume.clone(), Rc::new(RefCell::new(scan)));
            Ok(())
        })
        .await
    }

    /// Runs `task` after the writes before it, whether or not anyone awaits it.
    fn write<T: Clone + 'static>(&self, task: impl Future<Output = Result<T>> + 'static) -> Promise<Result<T>> {
        let previous = self.writes.borrow().clone();
        let result = rt::spawn(async move {
            previous.await;
            tick().await;
            task.await
        });
        let written = result.clone();
        self.writes.replace(rt::spawn(async move { _ = written.await }));
        result
    }

    // Nightly schedule

    fn schedule(&self) {
        if self.disposed.get() || !self.supported {
            return;
        }
        let now = now_ms();
        let today = Date::from_ms(now).set_hours(NIGHTLY_HOUR, 0, 0, 0);
        let next = if today.get_time() <= now as f64 { today.set_date(today.get_date() + 1) } else { today };
        let next = next.get_time() as i64;
        self.next_at.set(Some(next));
        let service = self.this.clone();
        let timer = rt::time::set_timeout(next - now, move || {
            let Some(this) = service.upgrade() else { return };
            this.timer.replace(None);
            this.schedule();
            rt::spawn(async move {
                if let Err(error) = this.run_nightly().await {
                    this.warn(&format!("[storage] nightly scan could not start: {}", error.message()));
                }
            })
            .detach();
        });
        self.timer.replace(Some(timer.unref()));
    }

    async fn run_nightly(&self) -> Result<()> {
        if self.running.borrow().is_some() || self.disposed.get() {
            return Ok(());
        }
        let Some(scanner) = self.locate().await?.filter(|scanner| scanner.version.is_some()) else { return Ok(()) };
        let now = now_ms();
        let mut due = self.volumes().await?;
        due.retain(|volume| {
            let last = self.last_scan(&volume.id, |summary| summary.finished_at.clone()).filter(|last| !last.is_empty());
            last.is_none_or(|last| now as f64 - rt::date::parse(&last) >= NIGHTLY_SKIP_MS as f64)
        });
        if due.is_empty() || self.running.borrow().is_some() || self.disposed.get() {
            return Ok(());
        }
        self.begin(due, StorageScanTrigger::Schedule, scanner);
        Ok(())
    }

    /// Never fails: the action already happened on disk, so a saved scan that cannot be rewritten (a full disk) is logged, and the
    /// in-memory tree, which every response is answered from, is still correct.
    async fn mutate(&self, apply: ScanEdit) -> Result<()> {
        // Applied before the load would be overwritten by it.
        self.ready.promise().await;
        if let Some(running) = &*self.running.borrow() {
            running.replay.borrow_mut().push(apply.clone());
        }
        let Some(this) = self.this.upgrade() else { return Ok(()) };
        let changed = self
            .write(async move {
                let scans: Vec<_> = this.scans.borrow().values().cloned().collect();
                let touched: Vec<_> = scans.into_iter().filter(|scan| apply(&mut scan.borrow_mut())).collect();
                for scan in &touched {
                    let writing = write_saved_scan(&this.dir, &scan.borrow());
                    if let Err(error) = writing.await {
                        let volume = scan.borrow().volume.clone();
                        this.warn(&format!("[storage] could not save the edited scan of {volume}: {}", error.message()));
                    }
                }
                Ok(!touched.is_empty())
            })
            .await?;
        if changed {
            self.publish();
        }
        Ok(())
    }

    /// The node of `path` in the first saved scan that holds it.
    fn node_of(&self, path: &str) -> Option<ScanNodeRef> {
        self.scans.borrow().values().find_map(|scan| find_node(&scan.borrow(), path)).map(|found| found.node)
    }
}
#[async_trait(?Send)]
impl StorageTreeMutations for StorageScanService {
    fn size_of(&self, path: &str) -> i64 {
        self.node_of(path).map_or(0, |node| node.borrow().size)
    }
    async fn apply_delete(&self, path: &str) -> Result<()> {
        let path = path.to_owned();
        self.mutate(Rc::new(move |scan| remove_from_scan(scan, &path))).await
    }
    async fn apply_partial_delete(&self, path: &str, exists: PathExists) -> Result<i64> {
        self.ready.promise().await;
        let Some(found) = self.node_of(path) else { return Ok(0) };
        // Only the chains leading to what could not be removed survive a recursive rm, so the walk descends into the few entries still
        // there and stops at each gone one.
        let mut gone: Vec<(String, i64)> = Vec::new();
        // The directories the walk is in, each with its next child.
        let mut open: Vec<(ScanNodeRef, String, usize)> = Vec::new();
        let mut visiting = Some((found, path.to_owned()));
        loop {
            if let Some((node, node_path)) = visiting.take() {
                if exists(&node_path).await {
                    open.push((node, node_path, 0));
                } else {
                    gone.push((node_path, node.borrow().size));
                }
            }
            let Some((node, node_path, next)) = open.last_mut() else { break };
            let child = node.borrow().children.as_ref().and_then(|children| children.get(*next).cloned());
            match child {
                Some(child) => {
                    *next += 1;
                    let child_path = child_path(node_path, &child.borrow().name);
                    visiting = Some((child, child_path));
                }
                None => _ = open.pop(),
            }
        }
        if gone.is_empty() {
            return Ok(0);
        }
        let freed = gone.iter().fold(0_i64, |sum, (_, size)| sum.saturating_add(*size));
        self.mutate(Rc::new(move |scan| gone.iter().fold(false, |changed, (path, _)| remove_from_scan(scan, path) || changed))).await?;
        Ok(freed)
    }
    async fn apply_rename(&self, from: &str, to: &str) -> Result<()> {
        let (from, to) = (from.to_owned(), to.to_owned());
        self.mutate(Rc::new(move |scan| rename_in_scan(scan, &from, &to))).await
    }
}

#[cfg(test)]
#[path = "scan_service_test.rs"]
mod scan_service_test;
