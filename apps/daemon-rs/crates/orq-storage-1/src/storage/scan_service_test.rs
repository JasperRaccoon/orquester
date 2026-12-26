//! Port of apps/daemon/src/storage/scan-service.test.ts
use super::super::store::{encode_saved_scan, scan_file_name};
use super::super::types::StorageGuardPort;
use super::*;
use orq_api_5::api_pkg::{StorageErrorCode, StorageNodeActions, StorageNodeKind, StorageNodeProject};
use rt::stream::Readable;
use rt::testing::{TempDir, temp_dir};

const GB: i64 = 1_000_000_000;

struct Allowed;
impl StorageGuardPort for Allowed {
    fn actions_for(&self, _path: &str, _kind: StorageNodeKind) -> StorageNodeActions {
        StorageNodeActions::default()
    }
    fn project_for(&self, _path: &str) -> Option<StorageNodeProject> {
        None
    }
}
fn query(path: Option<&str>, depth: Option<i64>) -> SubtreeQuery {
    SubtreeQuery { path: path.map(str::to_owned), depth, guard: Rc::new(Allowed) }
}

fn volume(id: &str) -> VolumeInfo {
    VolumeInfo {
        id: id.to_owned(),
        mount_point: id.to_owned(),
        device: format!("/dev/{}", id.len()),
        fs_type: "ext4".to_owned(),
        total_bytes: Some(1000 * GB),
        used_bytes: Some(700 * GB),
        free_bytes: Some(300 * GB),
    }
}

/// What gdu would export for `root`: /var/lib/blob (50 MB), /var/log.txt (9 MB), /swap (20 MB).
fn export_of(root: &str) -> String {
    format!(
        r#"[1,2,{{"progname":"gdu","progver":"v5.39.0"}},
[{{"name":{},"asize":79000000,"dsize":79020032}},
[{{"name":"var","asize":59000000,"dsize":59015168}},
[{{"name":"lib","asize":50000000,"dsize":50008064}},{{"name":"blob","asize":50000000,"dsize":50003968}}],
{{"name":"log.txt","asize":9000000,"dsize":9003008}}],
{{"name":"swap","asize":20000000,"dsize":20000768}}]]"#,
        rt::json::quote(root)
    )
}

const BLOB: i64 = 50003968;
const LOG: i64 = 9003008;
const SCANNED: i64 = 4096 * 3 + BLOB + LOG + 20000768;

async fn parsed(root: &str) -> ParsedScan {
    let options = PruneOptions { min_keep_bytes: 1024 * 1024, ..PruneOptions::default() };
    parse_gdu_export(Readable::from_chunks([export_of(root)]), options).await.unwrap()
}

/// A saved scan of `volume` a previous daemon wrote, finished at `finished_at` after 10 minutes.
async fn write_saved(base_dir: &TempDir, volume: &str, finished_at: Date) {
    let finished_at = finished_at.ms().unwrap();
    let root = parsed(volume).await.root;
    let (size, apparent, items) = (root.borrow().size, root.borrow().apparent, root.borrow().items);
    let summary = StorageScanSummary {
        started_at: rt::date::iso(finished_at - 600_000),
        finished_at: rt::date::iso(finished_at),
        duration_ms: 600_000,
        trigger: StorageScanTrigger::Manual,
        scanner_version: "v5.39.0".to_owned(),
        scanned_bytes: size,
        apparent_bytes: apparent,
        items,
        unreadable_dirs: 0,
        used_bytes_at_scan: Some(size),
        unaccounted_bytes: 0,
    };
    let dir = storage_scans_dir(base_dir);
    fs::mkdir(&dir, MkdirOptions::RECURSIVE).await.unwrap();
    let text = encode_saved_scan(&SavedScan { volume: volume.to_owned(), summary, root });
    fs::write_file(&join(&[&dir, &scan_file_name(volume)]), text).await.unwrap();
}

/// A scan the test ends.
#[derive(Clone)]
struct PendingRun {
    run: ScannerRun,
    settle: Deferred<Result<ParsedScan>>,
}
impl PendingRun {
    async fn finish(&self) {
        self.settle.resolve(Ok(parsed(&self.run.volume.id).await));
    }
}

type EventWaiter = (Box<dyn Fn(&StorageStatusResponse) -> bool>, Deferred<StorageStatusResponse>);

#[derive(Default)]
struct Seen {
    runs: Cell<usize>,
    run_waiters: RefCell<Vec<Deferred<PendingRun>>>,
    event_waiters: RefCell<Vec<EventWaiter>>,
}

struct HarnessOptions {
    volumes: Vec<VolumeInfo>,
    work_dir_free: i64,
    used_after: i64,
}
impl Default for HarnessOptions {
    fn default() -> Self {
        Self { volumes: vec![volume("/"), volume("/data")], work_dir_free: 100 * GB, used_after: SCANNED + 5 * GB }
    }
}

struct Harness {
    service: Rc<StorageScanService>,
    seen: Rc<Seen>,
}
impl Harness {
    /// A service that has not started.
    fn new(base_dir: &TempDir, options: HarnessOptions) -> Self {
        let seen = Rc::<Seen>::default();
        let HarnessOptions { volumes, work_dir_free, used_after } = options;
        let work_dir = storage_scans_dir(base_dir);
        let (scanning, publishing) = (seen.clone(), seen.clone());
        let service = StorageScanService::new(StorageScanServiceOptions {
            base_dir: base_dir.path().to_owned(),
            supported: Some(true),
            list_volumes: Some(Rc::new(move || {
                let volumes = volumes.clone();
                Box::pin(async move { Ok(volumes) })
            })),
            volume_space: Some(Rc::new(move |path| {
                let space = if path == work_dir {
                    VolumeSpace { used_bytes: Some(0), free_bytes: Some(work_dir_free), inodes_used: None, total_bytes: Some(1000 * GB) }
                } else {
                    VolumeSpace { used_bytes: Some(used_after), free_bytes: Some(0), inodes_used: Some(1_000_000), total_bytes: Some(1000 * GB) }
                };
                Box::pin(async move { Ok(space) })
            })),
            locate_scanner: Some(Rc::new(|| {
                Box::pin(async { Ok(Some(GduScanner { path: "/usr/local/bin/gdu".to_owned(), version: Some("v5.39.0".to_owned()) })) })
            })),
            run_scanner: Some(Rc::new(move |run| {
                let settle = Deferred::<Result<ParsedScan>>::new();
                let aborted = settle.clone();
                run.signal.on_abort(move |_| _ = aborted.reject(ScanCancelledError.into()));
                scanning.runs.set(scanning.runs.get() + 1);
                let mut waiters = scanning.run_waiters.borrow_mut();
                if !waiters.is_empty() {
                    waiters.remove(0).resolve(PendingRun { run, settle: settle.clone() });
                }
                Box::pin(settle.promise())
            })),
            publish: Some(Rc::new(move |channel, kind, payload| {
                assert_eq!((channel, kind), (STORAGE_EVENTS_CHANNEL, STORAGE_CHANGED_EVENT));
                let status: StorageStatusResponse = rt::json::from_value(payload).unwrap();
                publishing.event_waiters.borrow_mut().retain(|(matches, found)| !matches(&status) || !found.resolve(status.clone()));
            })),
            ..StorageScanServiceOptions::default()
        });
        Self { service, seen }
    }
    async fn started(base_dir: &TempDir, options: HarnessOptions) -> Self {
        let h = Self::new(base_dir, options);
        // start() publishes the loaded status; a test's waiters start after it.
        let loaded = h.next_event(|_| true);
        h.service.start().await.unwrap();
        loaded.await;
        h
    }
    fn next_run(&self) -> Promise<PendingRun> {
        let found = Deferred::new();
        self.seen.run_waiters.borrow_mut().push(found.clone());
        found.promise()
    }
    fn next_event(&self, matches: impl Fn(&StorageStatusResponse) -> bool + 'static) -> Promise<StorageStatusResponse> {
        let found = Deferred::new();
        self.seen.event_waiters.borrow_mut().push((Box::new(matches), found.clone()));
        found.promise()
    }
    /// Scans `/` to its end; the status published then.
    async fn scan_root(&self) -> StorageStatusResponse {
        let next_run = self.next_run();
        self.service.start_scan("/", None).await.unwrap();
        let finished = self.next_event(idle);
        next_run.await.finish().await;
        finished.await
    }
}

fn idle(status: &StorageStatusResponse) -> bool {
    status.scan == StorageScanState::Idle
}
fn last_scan(status: &StorageStatusResponse, id: &str) -> Option<StorageScanSummary> {
    status.volumes.iter().find(|entry| entry.id == id).unwrap().last_scan.clone()
}
#[track_caller]
fn assert_refused<T>(result: Result<T>, code: StorageErrorCode, status: u16) {
    let error = result.err().expect("refused");
    assert_eq!((error.code(), error.prop("status")), (Some(code.as_str()), Some(&status.into())));
}

/// a manual scan runs in the background, then its saved tree survives a restart
#[rt::test]
async fn a_manual_scan_runs_then_its_saved_tree_survives_a_restart() {
    let base_dir = temp_dir("storage-service-");
    let h = Harness::started(&base_dir, HarnessOptions::default()).await;
    let next_run = h.next_run();
    let started = h.service.start_scan("/", None).await.unwrap();
    let StorageScanState::Scanning { volume, trigger, expected_duration_ms, queued, .. } = started.scan else { panic!("idle") };
    assert_eq!((&*volume, trigger, expected_duration_ms, queued.len()), ("/", StorageScanTrigger::Manual, None, 0));
    let pending = next_run.await;
    // Other volumes below this one and the scans dir stay out of the scan; the keep threshold follows the disk.
    assert_eq!(pending.run.ignore, ["/data".to_owned(), storage_scans_dir(&base_dir)]);
    assert_eq!(pending.run.min_keep_bytes, 1_400_000);
    let finished = h.next_event(idle);
    pending.finish().await;
    let status = finished.await;
    let summary = last_scan(&status, "/").unwrap();
    assert_eq!((summary.trigger, &*summary.scanner_version), (StorageScanTrigger::Manual, "v5.39.0"));
    assert_eq!([summary.scanned_bytes, summary.items, summary.unaccounted_bytes], [SCANNED, 6, 5 * GB]);
    assert_eq!(last_scan(&status, "/data"), None);
    assert_eq!(fs::readdir(&storage_scans_dir(&base_dir)).await.unwrap(), [scan_file_name("/")]);

    h.service.dispose().await;
    let again = Harness::started(&base_dir, HarnessOptions::default()).await;
    let tree = again.service.tree("/", query(Some("/var"), Some(2))).await.unwrap();
    let children: Vec<_> = tree.root.children.iter().flatten().map(|child| (&*child.path, child.size_bytes)).collect();
    assert_eq!(children, [("/var/lib", BLOB + 4096), ("/var/log.txt", LOG)]);
    assert_eq!(tree.scan, summary);
    again.service.dispose().await;
}

/// one scan at a time: a second start is refused until the first is cancelled, which leaves no error
#[rt::test]
async fn a_second_start_is_refused_until_the_first_is_cancelled() {
    let base_dir = temp_dir("storage-service-");
    let h = Harness::started(&base_dir, HarnessOptions::default()).await;
    let next_run = h.next_run();
    h.service.start_scan("/", None).await.unwrap();
    let pending = next_run.await;
    assert_refused(h.service.start_scan("/data", None).await, StorageErrorCode::StorageScanRunning, 409);
    let status = h.service.cancel_scan().await.unwrap();
    assert!(pending.run.signal.aborted());
    assert_eq!((&status.scan, &status.last_error), (&StorageScanState::Idle, &None));
    assert_eq!(status.volumes[0].last_scan, None);
    let restarted = h.next_run();
    h.service.start_scan("/data", None).await.unwrap();
    assert_eq!(restarted.await.run.volume.id, "/data");
    h.service.dispose().await;
}

/// a failed scan is the last error until that volume scans successfully
#[rt::test]
async fn a_failed_scan_is_the_last_error_until_that_volume_scans() {
    let base_dir = temp_dir("storage-service-");
    let h = Harness::started(&base_dir, HarnessOptions::default()).await;
    let next_run = h.next_run();
    h.service.start_scan("/", None).await.unwrap();
    let finished = h.next_event(idle);
    next_run.await.settle.reject(rt::Error::new("gdu exited with code 1: open /x: no space left on device"));
    let failure = finished.await.last_error.unwrap();
    assert_eq!(failure.volume, "/");
    assert!(failure.message.contains("no space left"));

    assert_eq!(h.scan_root().await.last_error, None);
    h.service.dispose().await;
}

/// a scan does not start when the export would not fit on the disk
#[rt::test]
async fn a_scan_does_not_start_when_the_export_would_not_fit() {
    let base_dir = temp_dir("storage-service-");
    let h = Harness::started(&base_dir, HarnessOptions { work_dir_free: 100 * 1024 * 1024, ..HarnessOptions::default() }).await;
    let error = h.service.start_scan("/", None).await.unwrap_err();
    assert_eq!(error.code(), Some("STORAGE_ERROR"));
    assert!(error.message().contains("Not enough free disk space"));
    assert_eq!(h.seen.runs.get(), 0);
    assert_eq!(h.service.status().await.unwrap().scan, StorageScanState::Idle);
    h.service.dispose().await;
}

/// requests made before start() finishes wait for the saved scans, and the loaded status is published
#[rt::test]
async fn requests_made_before_start_finishes_wait_for_the_saved_scans() {
    let base_dir = temp_dir("storage-service-");
    let finished_at = Date::local(2026, 10, 12, 4, 10, 0, 0);
    write_saved(&base_dir, "/", finished_at).await;
    let h = Harness::new(&base_dir, HarnessOptions::default());
    let published = h.next_event(|_| true);
    let service = h.service.clone();
    let early = rt::spawn(async move { service.status().await });
    let service = h.service.clone();
    let scanning = rt::spawn(async move { service.start_scan("/", None).await });
    h.service.start().await.unwrap();
    let expected = Some(finished_at.to_iso_string().unwrap());
    assert_eq!(early.await.unwrap().volumes[0].last_scan.as_ref().map(|scan| scan.finished_at.clone()), expected);
    assert_eq!(published.await.volumes[0].last_scan.as_ref().map(|scan| scan.finished_at.clone()), expected);
    // The scan started after the load: it knows how long the last one took.
    let StorageScanState::Scanning { expected_duration_ms, .. } = scanning.await.unwrap().scan else { panic!("idle") };
    assert_eq!(expected_duration_ms, Some(600_000));
    h.service.dispose().await;
}

/// a corrupt saved scan loads as no scan, and a stale export is removed
#[rt::test]
async fn a_corrupt_saved_scan_loads_as_no_scan_and_a_stale_export_is_removed() {
    let base_dir = temp_dir("storage-service-");
    let dir = storage_scans_dir(&base_dir);
    fs::mkdir(&dir, MkdirOptions::RECURSIVE).await.unwrap();
    for (name, text) in [
        (scan_file_name("/"), r#"{"format":"orquester.storage-scan","version":1,"volume":"/","root":["#),
        (scan_file_name("/data"), r#"{"format":"orquester.storage-scan","version":99}"#),
        ("0b1c.export.json".to_owned(), "[1,2,"),
    ] {
        fs::write_file(&join(&[&dir, &name]), text).await.unwrap();
    }
    let h = Harness::started(&base_dir, HarnessOptions::default()).await;
    let status = h.service.status().await.unwrap();
    assert!(status.volumes.len() == 2 && status.volumes.iter().all(|entry| entry.last_scan.is_none()));
    assert_refused(h.service.tree("/", query(None, None)).await, StorageErrorCode::StorageNoScan, 404);
    assert_refused(h.service.tree("/nope", query(None, None)).await, StorageErrorCode::StorageUnknownVolume, 404);
    let mut left = fs::readdir(&dir).await.unwrap();
    left.sort();
    assert_eq!(left, [scan_file_name("/"), scan_file_name("/data")]);
    h.service.dispose().await;
}

/// the nightly run at 04:00 scans each volume in turn, skipping one scanned in the last 20 hours
#[rt::test(paused)]
async fn the_nightly_run_scans_each_volume_in_turn() {
    rt::time::mock_now(Date::local(2026, 10, 13, 12, 0, 0, 0).ms().unwrap());
    let four = |day| Date::local(2026, 10, day, 4, 0, 0, 0).to_iso_string().ok();
    let base_dir = temp_dir("storage-service-");
    // /data was scanned at 10:00 today: 18 h before tonight's run.
    write_saved(&base_dir, "/data", Date::local(2026, 10, 13, 10, 0, 0, 0)).await;
    let volumes = vec![volume("/"), volume("/data"), volume("/srv")];
    let h = Harness::started(&base_dir, HarnessOptions { volumes, ..HarnessOptions::default() }).await;
    assert_eq!(h.service.status().await.unwrap().next_scheduled_at, four(14));

    let next_run = h.next_run();
    rt::time::advance(16 * 60 * 60 * 1000 - 1).await;
    assert_eq!(h.seen.runs.get(), 0);
    rt::time::advance(1).await;
    let pending = next_run.await;
    assert_eq!(pending.run.volume.id, "/");
    let status = h.service.status().await.unwrap();
    let StorageScanState::Scanning { trigger, queued, .. } = status.scan else { panic!("idle") };
    assert_eq!((trigger, queued), (StorageScanTrigger::Schedule, vec!["/srv".to_owned()]));
    assert_eq!(status.next_scheduled_at, four(15));

    let next_run = h.next_run();
    pending.finish().await;
    let pending = next_run.await;
    assert_eq!(pending.run.volume.id, "/srv");
    let finished = h.next_event(idle);
    pending.finish().await;
    let done = finished.await;
    let scans: Vec<_> = done.volumes.iter().map(|entry| (&*entry.id, entry.last_scan.as_ref().map(|scan| scan.trigger))).collect();
    let (manual, schedule) = (Some(StorageScanTrigger::Manual), Some(StorageScanTrigger::Schedule));
    assert_eq!(scans, [("/", schedule), ("/data", manual), ("/srv", schedule)]);
    h.service.dispose().await;
}

/// deletes and renames update the saved tree, its file and its watchers; one made mid-scan is replayed
#[rt::test]
async fn deletes_and_renames_update_the_saved_tree() {
    let base_dir = temp_dir("storage-service-");
    let h = Harness::started(&base_dir, HarnessOptions::default()).await;
    h.scan_root().await;

    assert_eq!(h.service.size_of("/var/lib/blob"), BLOB);
    assert_eq!(h.service.size_of("/var/lib/missing"), 0);
    let changed = h.next_event(|_| true);
    h.service.apply_delete("/var/lib/blob").await.unwrap();
    let summary = last_scan(&changed.await, "/").unwrap();
    assert_eq!([summary.scanned_bytes, summary.items, summary.unaccounted_bytes], [SCANNED - BLOB, 5, 5 * GB]);
    h.service.apply_rename("/var", "/var2").await.unwrap();
    let tree = h.service.tree("/", query(None, Some(3))).await.unwrap();
    let var2 = tree.root.children.iter().flatten().find(|child| child.name == "var2").unwrap();
    assert_eq!(var2.size_bytes, 4096 * 2 + LOG);
    assert_eq!(var2.children.iter().flatten().map(|child| &*child.path).collect::<Vec<_>>(), ["/var2/log.txt", "/var2/lib"]);
    assert_eq!(h.service.size_of("/var/log.txt"), 0);
    assert_eq!(h.service.size_of("/var2/log.txt"), LOG);

    // A restart sees the edited tree.
    h.service.dispose().await;
    let again = Harness::started(&base_dir, HarnessOptions::default()).await;
    assert_eq!(again.service.size_of("/var2/log.txt"), LOG);
    assert_eq!(again.service.size_of("/var2/lib/blob"), 0);

    // gdu may already have walked a path deleted while it runs: the result is corrected.
    let next_run = again.next_run();
    again.service.start_scan("/", None).await.unwrap();
    let pending = next_run.await;
    again.service.apply_delete("/swap").await.unwrap();
    let finished = again.next_event(idle);
    pending.finish().await;
    finished.await;
    assert_eq!(again.service.size_of("/swap"), 0);
    assert_eq!(again.service.size_of("/var/lib/blob"), BLOB);
    again.service.dispose().await;
}

/// a delete that stopped partway drops only the entries gone from disk
#[rt::test]
async fn a_delete_that_stopped_partway_drops_only_the_entries_gone() {
    let base_dir = temp_dir("storage-service-");
    let h = Harness::started(&base_dir, HarnessOptions::default()).await;
    h.scan_root().await;

    // rm removed /var/lib/blob, then stopped at /var/log.txt: /var and /var/lib are still there.
    let finished = h.next_event(|_| true);
    let exists: PathExists = Rc::new(|path| {
        let there = path != "/var/lib/blob";
        Box::pin(async move { there })
    });
    let freed = h.service.apply_partial_delete("/var", exists).await.unwrap();
    finished.await;
    assert_eq!(freed, BLOB);
    assert_eq!(h.service.size_of("/var/lib/blob"), 0);
    assert_eq!(h.service.size_of("/var/log.txt"), LOG);
    assert_eq!(h.service.size_of("/var"), 4096 * 2 + LOG);
    h.service.dispose().await;
}

/// a delete made mid-scan, before the used space is read, leaves used and unaccounted as the disk reports them
#[rt::test]
async fn a_delete_made_mid_scan_leaves_used_and_unaccounted_as_reported() {
    // The disk's used space, read once gdu is done, no longer holds /var/lib/blob.
    let used_after = SCANNED - BLOB + 5 * GB;
    let base_dir = temp_dir("storage-service-");
    let h = Harness::started(&base_dir, HarnessOptions { used_after, ..HarnessOptions::default() }).await;
    let next_run = h.next_run();
    h.service.start_scan("/", None).await.unwrap();
    let pending = next_run.await;
    h.service.apply_delete("/var/lib/blob").await.unwrap();
    let finished = h.next_event(idle);
    pending.finish().await;
    let summary = last_scan(&finished.await, "/").unwrap();
    assert_eq!(
        (summary.scanned_bytes, summary.used_bytes_at_scan, summary.unaccounted_bytes),
        (SCANNED - BLOB, Some(used_after), 5 * GB)
    );
    h.service.dispose().await;
}
